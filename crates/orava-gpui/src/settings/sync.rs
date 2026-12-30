//! 同步标签页：P2P 同步（orava-sync + orava-net）+ 离线加密信箱（orava-mailbox）。
//! 对齐 SyncSettings.tsx + MailboxSettings.tsx。
use crate::{
    icons::{ALERT_CIRCLE, DELETE02, SHIELD01, VIEW_ICON, VIEW_OFF},
    settings::{
        BadgeTone, ButtonVariant, alert_banner, badge, col, field_box, glass_button, glass_card,
        glass_icon_button, row, section_title, segmented_item, segmented_rail, setting_row,
        svg_icon, tr,
    },
    settings_model::{
        ALLOWED_IMAGE_MAX_MB, ALLOWED_MAILBOX_POLL_SECS, ALLOWED_MAILBOX_RETENTION_DAYS,
        ALLOWED_UCB_WINDOW_SECS, GpuiSettings, MailboxProviderSetting, MailboxRunPhase,
        MailboxStatusSnapshot, RelayModeSetting, current_default_sync_port, short_device_id,
    },
    settings_window::{PairTab, SettingsWindow},
    theme::{BASE, CARD_RADIUS, CONTROL, Palette, SMALL, code_font, nested_corner_radius},
};
use gpui::{prelude::*, *};
use gpui_component::input::Input;
use orava_store::SyncMode;
use orava_sync::{PeerConnectionState, RegularPath};

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) enum MailboxViewState {
    Unconfigured,
    Ready,
    Syncing,
    Backoff,
    CircuitBroken,
    Paused,
}

pub(crate) fn mailbox_is_configured(mb: &MailboxStatusSnapshot, settings: &GpuiSettings) -> bool {
    mb.configured
        || settings
            .mailbox_bucket
            .as_deref()
            .is_some_and(|b| !b.trim().is_empty())
}

pub(crate) fn resolve_mailbox_view_state(
    configured: bool,
    enabled: bool,
    phase: MailboxRunPhase,
) -> MailboxViewState {
    if !configured {
        return MailboxViewState::Unconfigured;
    }
    if !enabled {
        return MailboxViewState::Paused;
    }
    match phase {
        MailboxRunPhase::Idle => MailboxViewState::Ready,
        MailboxRunPhase::Syncing => MailboxViewState::Syncing,
        MailboxRunPhase::Backoff => MailboxViewState::Backoff,
        MailboxRunPhase::CircuitBroken => MailboxViewState::CircuitBroken,
        MailboxRunPhase::Disabled => MailboxViewState::Paused,
    }
}

fn format_mailbox_poll_interval(poll_secs: u32, en: bool) -> String {
    match poll_secs {
        30 => tr(en, "30 秒", "30s").to_owned(),
        60 => tr(en, "60 秒", "60s").to_owned(),
        180 => tr(en, "3 分钟", "3 min").to_owned(),
        300 => tr(en, "5 分钟", "5 min").to_owned(),
        other if other >= 60 && other.is_multiple_of(60) => {
            let mins = other / 60;
            if en {
                format!("{mins} min")
            } else {
                format!("{mins} 分钟")
            }
        }
        other => {
            if en {
                format!("{other}s")
            } else {
                format!("{other} 秒")
            }
        }
    }
}

/// 返回脱敏后的离线加密信箱记录摘要：(后端名称, Bucket + 保留天数 + 检查间隔)。
/// 绝不裸露 Account ID、Endpoint、Prefix、Access Key 或 Secret Key。
pub(crate) fn format_mailbox_record_summary(
    provider: MailboxProviderSetting,
    bucket: Option<&str>,
    retention_days: u16,
    poll_secs: u32,
    en: bool,
) -> (String, String) {
    let provider_name = match provider {
        MailboxProviderSetting::R2 => "Cloudflare R2".to_owned(),
        MailboxProviderSetting::CustomS3 => tr(en, "自定义 S3", "Custom S3").to_owned(),
    };
    let poll = format_mailbox_poll_interval(poll_secs, en);
    let policy = if en {
        format!("Retain {retention_days}d · Every {poll}")
    } else {
        format!("保留 {retention_days} 天 · 每 {poll}检查")
    };
    let clean_bucket = bucket.map(str::trim).filter(|b| !b.is_empty());
    let detail = match clean_bucket {
        Some(b) => format!("Bucket: {b} · {policy}"),
        None => policy,
    };
    (provider_name, detail)
}

fn mailbox_error_text(code: &str, en: bool) -> &'static str {
    match code {
        "mailbox_invalid_config" => tr(
            en,
            "配置不合法：仅支持公网 https:// 端点，请检查 Account ID / 端点、Bucket 名称与凭据。",
            "Invalid config: public https:// endpoint, bucket and credentials are required.",
        ),
        "mailbox_auth_failed" => tr(
            en,
            "凭据无效或 Bucket 权限不足（HTTP 401/403），请检查 API Token 后重试。",
            "Invalid credentials or insufficient bucket permissions (HTTP 401/403).",
        ),
        "mailbox_bucket_not_found" => tr(
            en,
            "存储桶不存在或 Endpoint / Region 不匹配（HTTP 404）。",
            "Bucket not found or endpoint/region mismatch (HTTP 404).",
        ),
        "mailbox_timeout" => tr(
            en,
            "连接超时，请检查网络或代理设置后重试。",
            "Connection timed out. Check network or proxy settings.",
        ),
        "mailbox_network_error" => tr(
            en,
            "网络暂时不可达，请检查端点地址与网络连接。",
            "Network unreachable. Check endpoint URL and connection.",
        ),
        "mailbox_storage_error" => tr(
            en,
            "系统钥匙串或本地数据库读写失败。",
            "Failed to access OS keyring or local store.",
        ),
        _ => tr(
            en,
            "离线信箱操作未能完成，请检查配置并重试。",
            "Mailbox operation failed. Check configuration and try again.",
        ),
    }
}

pub fn render(this: &mut SettingsWindow, p: Palette, cx: &mut Context<SettingsWindow>) -> Div {
    let en = this.settings.is_english();
    let sync = this.sync_status.clone();
    let mb = this.mailbox_status.clone();

    let (status_pill_text, status_pill_tone) = if !this.settings.sync_enabled {
        (tr(en, "已暂停", "Paused").to_owned(), BadgeTone::Neutral)
    } else if sync.transport_start_failed {
        (
            tr(en, "启动失败", "Start failed").to_owned(),
            BadgeTone::Danger,
        )
    } else if !sync.transport_ready {
        (tr(en, "启动中", "Starting").to_owned(), BadgeTone::Neutral)
    } else {
        (
            if en {
                format!("Online · {} devices", sync.online_count)
            } else {
                format!("已在线 · {} 台设备", sync.online_count)
            },
            BadgeTone::Active,
        )
    };

    // 顶部标题（带同步状态胶囊 + 实时保存反馈）
    let heading = row()
        .w_full()
        .justify_between()
        .gap(px(8.))
        .child(
            row()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(px(20.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.ink)
                        .child(tr(en, "同步", "Sync")),
                )
                .child(badge(status_pill_text, status_pill_tone, p)),
        )
        .child(this.render_feedback(p));

    // ===== 分组 1 · 常规 =====
    let general_card = glass_card(p)
        .child(setting_row(
            tr(en, "跨设备同步", "Cross-device sync"),
            Some(
                tr(
                    en,
                    "通过 iroh P2P 端到端加密在你的多台设备间同步剪贴历史。",
                    "End-to-end encrypted P2P clipboard sync across your devices via iroh.",
                )
                .into(),
            ),
            this.render_animated_switch("sync-enabled", this.settings.sync_enabled, false, p, cx)
                .on_click(cx.listener(|this, _, w, cx| {
                    let next = !this.settings.sync_enabled;
                    this.update_settings(w, cx, |s| s.sync_enabled = next);
                })),
            true,
            p,
        ))
        .child(setting_row(
            format!(
                "{} · {}",
                tr(en, "本机身份", "This device"),
                if sync.device_name.is_empty() {
                    "Orava"
                } else {
                    sync.device_name.as_str()
                }
            ),
            Some(
                if sync.local_device_id.is_empty() {
                    tr(en, "正在初始化设备身份…", "Initializing identity…").to_owned()
                } else {
                    short_device_id(&sync.local_device_id)
                }
                .into(),
            ),
            glass_button(
                "sync-copy-id",
                tr(en, "复制 ID", "Copy ID"),
                ButtonVariant::Secondary,
                sync.local_device_id.is_empty(),
                p,
            )
            .on_click(cx.listener(|this, _, _, _| {
                let id = this.sync_status.local_device_id.clone();
                if !id.is_empty() {
                    let _ = this
                        .actions
                        .send(crate::cards::Action::CopySettingsText(id));
                }
            })),
            false,
            p,
        ));

    // ===== 分组 2 · 已配对设备 =====
    let devices_header = row()
        .w_full()
        .justify_between()
        .child(section_title(tr(en, "已配对设备", "Paired devices"), p))
        .child(
            row()
                .gap(px(8.))
                .child(
                    glass_button(
                        "sync-now-btn",
                        tr(en, "立即同步", "Sync now"),
                        ButtonVariant::Secondary,
                        !this.settings.sync_enabled
                            || !sync.transport_ready
                            || sync.devices.is_empty(),
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_feedback_ok("正在尝试与已配对设备同步…", cx);
                        let _ = this.actions.send(crate::cards::Action::SyncNow);
                    })),
                )
                .child(
                    glass_button(
                        "sync-pair-toggle",
                        tr(en, "+ 配对设备", "+ Pair device"),
                        ButtonVariant::Primary,
                        false,
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.pair_panel_open = !this.pair_panel_open;
                        this.pair_error = None;
                        cx.notify();
                    })),
                ),
        );

    let pair_panel = this.pair_panel_open.then(|| {
        glass_card(p).child(
            col()
                .w_full()
                .p(px(16.))
                .gap(px(10.))
                .child(
                    row()
                        .w_full()
                        .justify_between()
                        .child(
                            segmented_rail(p)
                                .child(
                                    segmented_item(
                                        "sync-pair-tab-join",
                                        tr(en, "输入对方邀请码", "Enter invite"),
                                        this.pair_tab == PairTab::Join,
                                        false,
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.pair_tab = PairTab::Join;
                                            this.pair_error = None;
                                            cx.notify();
                                        },
                                    )),
                                )
                                .child(
                                    segmented_item(
                                        "sync-pair-tab-create",
                                        tr(en, "生成本机邀请码", "Create invite"),
                                        this.pair_tab == PairTab::Create,
                                        false,
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.pair_tab = PairTab::Create;
                                            this.pair_error = None;
                                            cx.notify();
                                        },
                                    )),
                                ),
                        )
                        .child(
                            glass_button(
                                "sync-pair-close",
                                tr(en, "收起", "Close"),
                                ButtonVariant::Ghost,
                                false,
                                p,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pair_panel_open = false;
                                cx.notify();
                            })),
                        ),
                )
                .when(this.pair_tab == PairTab::Join, |v| {
                    v.child(
                        row()
                            .w_full()
                            .gap(px(8.))
                            .child(
                                // §5.2.1：同步配对输入框左下紧邻分组卡片（R=14, s=1, p=16 => d=17 -> 7px）
                                field_box(p)
                                    .rounded_bl(px(nested_corner_radius(
                                        CARD_RADIUS,
                                        CONTROL,
                                        17.0,
                                        32.0,
                                    )))
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div().flex_1().min_w_0().child(
                                            Input::new(&this.join_token_input)
                                                .appearance(false)
                                                .bordered(false)
                                                .text_size(px(12.)),
                                        ),
                                    ),
                            )
                            .child(
                                glass_button(
                                    "sync-pair-submit",
                                    if this.pairing_busy {
                                        tr(en, "配对中…", "Pairing…")
                                    } else {
                                        tr(en, "配对设备", "Pair")
                                    },
                                    ButtonVariant::Primary,
                                    this.pairing_busy || !this.settings.sync_enabled,
                                    p,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.submit_pair_token(cx);
                                    },
                                )),
                            ),
                    )
                })
                .when(this.pair_tab == PairTab::Create, |v| {
                    v.child(div().text_size(px(12.)).text_color(p.muted).child(tr(
                        en,
                        "生成 5 分钟有效的一次性邀请码，在另一台设备粘贴即可完成端到端加密配对。",
                        "Generate a 5-minute one-time invite token to pair another device.",
                    )))
                    .child(
                        row()
                            .gap(px(8.))
                            .child(
                                glass_button(
                                    "sync-create-invite",
                                    tr(en, "生成配对邀请码", "Generate invite"),
                                    ButtonVariant::Primary,
                                    !this.settings.sync_enabled || !sync.transport_ready,
                                    p,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.pair_error = None;
                                        let _ = this
                                            .actions
                                            .send(crate::cards::Action::SyncCreateInvite);
                                        cx.notify();
                                    },
                                )),
                            )
                            .when_some(this.invite_token.clone(), |r, tok| {
                                r.child(
                                    glass_button(
                                        "sync-copy-invite",
                                        tr(en, "复制邀请码", "Copy invite"),
                                        ButtonVariant::Secondary,
                                        false,
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, _| {
                                            let _ = this.actions.send(
                                                crate::cards::Action::CopySettingsText(tok.clone()),
                                            );
                                        },
                                    )),
                                )
                            }),
                    )
                    .when_some(this.invite_token.clone(), |col_el, tok| {
                        col_el.child(
                            div()
                                .w_full()
                                .p(px(10.))
                                .rounded(px(CONTROL))
                                .bg(p.paper)
                                .border_1()
                                .border_color(p.line)
                                .font(code_font())
                                .text_size(px(SMALL))
                                .text_color(p.ink)
                                .child(tok),
                        )
                    })
                })
                .when_some(this.pair_error.clone(), |v, err| {
                    v.child(div().text_size(px(12.)).text_color(p.danger).child(err))
                }),
        )
    });

    let devices_card = glass_card(p).child(
        col()
            .w_full()
            .p(px(16.))
            .gap(px(10.))
            .when(sync.devices.is_empty(), |v| {
                v.child(
                    div()
                        .w_full()
                        .py(px(8.))
                        .text_center()
                        .text_size(px(12.))
                        .text_color(p.muted)
                        .child(tr(en, "还没有已配对的设备", "No paired devices yet")),
                )
            })
            .children(sync.devices.iter().enumerate().map(|(idx, dev)| {
                let dev_id = dev.device_id.clone();
                let dev_id_rm = dev.device_id.clone();
                let state_text = match dev.state {
                    PeerConnectionState::Live => tr(en, "在线", "Online"),
                    PeerConnectionState::Connecting => tr(en, "连接中", "Connecting"),
                    PeerConnectionState::Handshaking => tr(en, "握手中", "Handshaking"),
                    PeerConnectionState::CatchingUp => tr(en, "同步中", "Syncing"),
                    PeerConnectionState::Backoff => tr(en, "等待重连", "Backoff"),
                    PeerConnectionState::Idle => tr(en, "未连接", "Offline"),
                };
                let state_tone = if matches!(
                    dev.state,
                    PeerConnectionState::Live | PeerConnectionState::CatchingUp
                ) {
                    BadgeTone::Active
                } else {
                    BadgeTone::Neutral
                };
                let route_label = match (dev.state, dev.transport_path, dev.rtt_ms) {
                    (PeerConnectionState::Live, RegularPath::Direct, Some(rtt)) => {
                        Some(format!("直连 · {rtt} ms"))
                    }
                    (PeerConnectionState::Live, RegularPath::Relay, Some(rtt)) => {
                        Some(format!("中继 · {rtt} ms"))
                    }
                    (PeerConnectionState::Live, RegularPath::Mixed, Some(rtt)) => {
                        Some(format!("直连+中继 · {rtt} ms"))
                    }
                    _ => None,
                };
                let next_mode = match dev.sync_mode {
                    SyncMode::Both => SyncMode::Send,
                    SyncMode::Send => SyncMode::Recv,
                    SyncMode::Recv => SyncMode::Off,
                    SyncMode::Off => SyncMode::Both,
                };
                let mode_text = match dev.sync_mode {
                    SyncMode::Both => tr(en, "双向", "Both"),
                    SyncMode::Send => tr(en, "仅发送", "Send"),
                    SyncMode::Recv => tr(en, "仅接收", "Recv"),
                    SyncMode::Off => tr(en, "暂停", "Off"),
                };

                row()
                    .w_full()
                    .justify_between()
                    .gap(px(12.))
                    .when(idx > 0, |v| v.pt(px(10.)).border_t_1().border_color(p.line))
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(3.))
                            .child(
                                row()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .text_size(px(BASE))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.ink)
                                            .child(dev.name.clone()),
                                    )
                                    .child(badge(state_text, state_tone, p))
                                    .when_some(route_label, |r, lbl| {
                                        r.child(badge(lbl, BadgeTone::Neutral, p))
                                    }),
                            )
                            .child(div().text_size(px(12.)).text_color(p.muted).child(format!(
                                "{} · {}",
                                dev.platform,
                                short_device_id(&dev.device_id)
                            ))),
                    )
                    .child(
                        row()
                            .gap(px(6.))
                            .child(
                                glass_button(
                                    ("sync-dev-mode", idx),
                                    mode_text,
                                    ButtonVariant::Secondary,
                                    false,
                                    p,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, _| {
                                        let _ = this.actions.send(
                                            crate::cards::Action::SyncSetDeviceMode {
                                                device_id: dev_id.clone(),
                                                mode: next_mode,
                                            },
                                        );
                                    },
                                )),
                            )
                            .child(
                                glass_icon_button(
                                    ("sync-dev-rm", idx),
                                    DELETE02,
                                    tr(en, "移除", "Remove"),
                                    ButtonVariant::Destructive,
                                    false,
                                    p,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, _| {
                                        let _ = this.actions.send(
                                            crate::cards::Action::SyncRemoveDevice(
                                                dev_id_rm.clone(),
                                            ),
                                        );
                                    },
                                )),
                            ),
                    )
            })),
    );

    // ===== 分组 3 · 内容与附件 =====
    let ucb_window_row = this.settings.universal_clipboard.then(|| {
        let ctrl = segmented_rail(p).children(ALLOWED_UCB_WINDOW_SECS.into_iter().map(|secs| {
            let label = if en {
                format!("{secs}s")
            } else {
                format!("{secs} 秒")
            };
            segmented_item(
                ("sync-ucb-win", secs as usize),
                label,
                this.settings.universal_clipboard_window_secs == secs,
                false,
                p,
            )
            .on_click(cx.listener(move |this, _, w, cx| {
                this.update_settings(w, cx, |s| s.universal_clipboard_window_secs = secs);
            }))
        }));
        setting_row(
            tr(en, "自动写入时间窗", "Auto-paste window"),
            None,
            ctrl,
            false,
            p,
        )
    });

    let img_limit_ctrl = segmented_rail(p).children(ALLOWED_IMAGE_MAX_MB.into_iter().map(|mb| {
        let label = if mb == 0 {
            tr(en, "仅手动", "Manual").to_owned()
        } else {
            format!("{mb} MB")
        };
        segmented_item(
            ("sync-img-lim", mb as usize),
            label,
            this.settings.auto_fetch_image_max_mb == mb,
            false,
            p,
        )
        .on_click(cx.listener(move |this, _, w, cx| {
            this.update_settings(w, cx, |s| s.auto_fetch_image_max_mb = mb);
        }))
    }));

    let content_card = glass_card(p)
        .child(setting_row(
            tr(en, "通用剪贴板", "Universal Clipboard"),
            Some(
                tr(
                    en,
                    "远端新内容在时间窗内到达时自动写入本机剪贴板。",
                    "Auto-write recent remote clips to this clipboard.",
                )
                .into(),
            ),
            this.render_animated_switch(
                "sync-ucb",
                this.settings.universal_clipboard,
                false,
                p,
                cx,
            )
            .on_click(cx.listener(|this, _, w, cx| {
                let next = !this.settings.universal_clipboard;
                this.update_settings(w, cx, |s| s.universal_clipboard = next);
            })),
            true,
            p,
        ))
        .when_some(ucb_window_row, |v, r| v.child(r))
        .child(setting_row(
            tr(en, "图片自动拉取上限", "Auto-download images"),
            Some(
                if this.settings.auto_fetch_image_max_mb == 0 {
                    tr(
                        en,
                        "不后台自动下载图片，仅在点击预览或复制时按需拉取。",
                        "Images load on demand only.",
                    )
                    .to_owned()
                } else {
                    format!(
                        "≤ {} MB 的图片后台自动下载，超限图片点击预览时按需拉取。",
                        this.settings.auto_fetch_image_max_mb
                    )
                }
                .into(),
            ),
            img_limit_ctrl,
            false,
            p,
        ));

    // ===== 分组 4 · 网络与连接 =====
    let relay_ctrl = segmented_rail(p)
        .child(
            segmented_item(
                "sync-relay-default",
                tr(en, "自动", "Auto"),
                this.settings.relay_mode == RelayModeSetting::Default,
                false,
                p,
            )
            .on_click(cx.listener(|this, _, w, cx| {
                this.update_settings(w, cx, |s| s.relay_mode = RelayModeSetting::Default);
            })),
        )
        .child(
            segmented_item(
                "sync-relay-custom",
                tr(en, "自建中继", "Custom"),
                this.settings.relay_mode == RelayModeSetting::Custom,
                false,
                p,
            )
            .on_click(cx.listener(|this, _, w, cx| {
                this.update_settings(w, cx, |s| s.relay_mode = RelayModeSetting::Custom);
            })),
        )
        .child(
            segmented_item(
                "sync-relay-disabled",
                tr(en, "仅直连", "Direct only"),
                this.settings.relay_mode == RelayModeSetting::Disabled,
                false,
                p,
            )
            .on_click(cx.listener(|this, _, w, cx| {
                this.update_settings(w, cx, |s| s.relay_mode = RelayModeSetting::Disabled);
            })),
        );

    let custom_relay_box = (this.settings.relay_mode == RelayModeSetting::Custom).then(|| {
        col()
            .w_full()
            .px(px(16.))
            .pb(px(12.))
            .gap(px(8.))
            .child(
                row()
                    .w_full()
                    .gap(px(8.))
                    .child(
                        field_box(p).flex_1().min_w_0().child(
                            div().flex_1().min_w_0().child(
                                Input::new(&this.custom_relay_input)
                                    .appearance(false)
                                    .bordered(false)
                                    .text_size(px(12.)),
                            ),
                        ),
                    )
                    .child(
                        glass_button(
                            "sync-relay-test",
                            tr(en, "测活", "Test"),
                            ButtonVariant::Secondary,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            let url = this.custom_relay_input.read(cx).value().trim().to_owned();
                            if orava_net::validate_relay_url(&url).is_err() {
                                this.relay_test_msg =
                                    Some((true, "请输入有效的 https:// 中继地址".to_owned()));
                                cx.notify();
                                return;
                            }
                            this.relay_test_msg = Some((false, "正在测活…".to_owned()));
                            let _ = this.actions.send(crate::cards::Action::SyncTestRelay(url));
                            cx.notify();
                        })),
                    )
                    .child(
                        glass_button(
                            "sync-relay-save",
                            tr(en, "保存", "Save"),
                            ButtonVariant::Primary,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _, w, cx| {
                            let url = this.custom_relay_input.read(cx).value().trim().to_owned();
                            if orava_net::validate_relay_url(&url).is_err() {
                                this.relay_test_msg =
                                    Some((true, "请输入有效的 https:// 中继地址".to_owned()));
                                cx.notify();
                                return;
                            }
                            this.update_settings(w, cx, |s| {
                                s.relay_mode = RelayModeSetting::Custom;
                                s.custom_relay_url = Some(url);
                            });
                        })),
                    ),
            )
            .when_some(this.relay_test_msg.clone(), |v, (is_err, msg)| {
                v.child(
                    div()
                        .text_size(px(12.))
                        .text_color(if is_err { p.danger } else { p.success })
                        .child(msg),
                )
            })
    });

    let port_ctrl = row()
        .gap(px(8.))
        .child(
            field_box(p).w(px(110.)).child(
                div().flex_1().min_w_0().child(
                    Input::new(&this.sync_port_input)
                        .appearance(false)
                        .bordered(false)
                        .text_size(px(12.)),
                ),
            ),
        )
        .child(
            glass_button(
                "sync-port-save",
                tr(en, "保存", "Save"),
                ButtonVariant::Secondary,
                false,
                p,
            )
            .on_click(cx.listener(|this, _, w, cx| {
                this.save_sync_port(w, cx);
            })),
        );

    let network_card = glass_card(p)
        .child(setting_row(
            tr(en, "中继模式", "Connection policy"),
            Some(
                match this.settings.relay_mode {
                    RelayModeSetting::Default => tr(en, "优先直连，直连失败时使用默认中继。", "Direct first, fallback to default relay."),
                    RelayModeSetting::Custom => tr(en, "优先直连，直连失败时使用自建中继。", "Direct first, fallback to custom relay."),
                    RelayModeSetting::Disabled => tr(en, "禁用中继，仅通过局域网或直连地址通信。", "Direct LAN/IP connections only."),
                }
                .into(),
            ),
            relay_ctrl,
            true,
            p,
        ))
        .when_some(custom_relay_box, |v, b| v.child(b))
        .child(setting_row(
            tr(en, "局域网自动发现", "LAN auto-discovery"),
            Some(tr(en, "在同局域网内自动发现已配对设备并优先建立直连。", "Discover paired peers on local network.").into()),
            this.render_animated_switch("sync-lan", this.settings.lan_discovery, false, p, cx)
                .on_click(cx.listener(|this, _, w, cx| {
                    let next = !this.settings.lan_discovery;
                    this.update_settings(w, cx, |s| s.lan_discovery = next);
                })),
            false,
            p,
        ))
        .child(setting_row(
            tr(en, "同步 UDP 端口", "UDP sync port"),
            Some(
                {
                    let port = current_default_sync_port();
                    if crate::is_dev_build() {
                        if en {
                            format!("Default {port} in dev mode (keeps 41842 free); leave blank for random.")
                        } else {
                            format!("开发模式默认 {port}（避开正式版 41842 防止冲突）；留空由系统随机分配。")
                        }
                    } else if en {
                        format!("Default {port}; leave blank for an automatically assigned port.")
                    } else {
                        format!("默认 {port}，方便路由器或防火墙放行；留空由系统随机分配。")
                    }
                }
                .into(),
            ),
            port_ctrl,
            false,
            p,
        ))
        .when(!sync.local_direct_addrs.is_empty(), |v| {
            v.child(
                col()
                    .w_full()
                    .p(px(16.))
                    .gap(px(6.))
                    .border_t_1()
                    .border_color(p.line)
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.ink)
                            .child(tr(en, "本机监听地址", "Local listen addresses")),
                    )
                    .child(
                        row()
                            .flex_wrap()
                            .gap(px(6.))
                            .children(sync.local_direct_addrs.iter().take(4).map(|addr| {
                                div()
                                    .px(px(8.))
                                    .py(px(2.))
                                    .rounded_full()
                                    .bg(p.paper)
                                    .border_1()
                                    .border_color(p.line)
                                    .font(code_font())
                                    .text_size(px(SMALL))
                                    .text_color(p.ink)
                                    .child(addr.clone())
                            })),
                    ),
            )
        });

    // ===== 分组 5 · 离线加密信箱（Cloudflare R2 / 自定义 S3） =====
    let mb_configured = mailbox_is_configured(&mb, &this.settings);
    let mb_view_state =
        resolve_mailbox_view_state(mb_configured, this.settings.mailbox_enabled, mb.phase);
    let (mb_header_badge_text, mb_header_badge_tone) = match mb_view_state {
        MailboxViewState::Unconfigured => (tr(en, "未配置", "Not configured"), BadgeTone::Neutral),
        MailboxViewState::Ready | MailboxViewState::Syncing => (
            tr(en, "已配置 · 已启用", "Configured · Active"),
            BadgeTone::Success,
        ),
        MailboxViewState::Paused => (
            tr(en, "已配置 · 已暂停", "Configured · Paused"),
            BadgeTone::Neutral,
        ),
        MailboxViewState::Backoff => (tr(en, "等待重试", "Retrying"), BadgeTone::Warning),
        MailboxViewState::CircuitBroken => (tr(en, "凭据异常", "Auth error"), BadgeTone::Danger),
    };
    let (mb_phase_badge_text, mb_phase_badge_tone) = match mb_view_state {
        MailboxViewState::Ready => (tr(en, "已就绪", "Ready"), BadgeTone::Success),
        MailboxViewState::Syncing => (tr(en, "同步中", "Syncing"), BadgeTone::Success),
        MailboxViewState::Backoff => (tr(en, "等待重试", "Retrying"), BadgeTone::Warning),
        MailboxViewState::CircuitBroken => (tr(en, "凭据异常", "Auth error"), BadgeTone::Danger),
        MailboxViewState::Paused | MailboxViewState::Unconfigured => {
            (tr(en, "已暂停", "Paused"), BadgeTone::Neutral)
        }
    };

    let mb_record_card = mb_configured.then(|| {
        let (provider_name, summary_detail) = format_mailbox_record_summary(
            this.settings.mailbox_provider,
            this.settings.mailbox_bucket.as_deref(),
            this.settings.mailbox_retention_days,
            this.settings.mailbox_poll_interval_secs,
            en,
        );
        let (bucket_chip, policy_chip) = if summary_detail.starts_with("Bucket: ") {
            match summary_detail.split_once(" · ") {
                Some((bucket_part, policy_part)) => {
                    (Some(bucket_part.to_owned()), policy_part.to_owned())
                }
                None => (None, summary_detail),
            }
        } else {
            (None, summary_detail)
        };
        let record_chip = |text: String, fg: Rgba| {
            div()
                .flex_none()
                .px(px(8.))
                .py(px(2.))
                .rounded_full()
                .bg(p.card)
                .border_1()
                .border_color(p.line)
                .text_size(px(SMALL))
                .font_weight(FontWeight::MEDIUM)
                .text_color(fg)
                .whitespace_nowrap()
                .child(text)
        };
        // §5.2.1：嵌套在 glass_card(R=14, s=1) 内部 p=16 => d=17，按公式取 7px
        let record_radius = nested_corner_radius(CARD_RADIUS, CONTROL, 17.0, 64.0);
        let has_below =
            this.mb_clear_confirm || mb.last_error_code.is_some() || this.mb_editor_open;
        let mb_switch = this
            .render_animated_switch(
                "mb-enabled-sw",
                this.settings.mailbox_enabled,
                this.mb_busy,
                p,
                cx,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                if this.settings.mailbox_enabled {
                    this.mb_busy = true;
                    let _ = this.actions.send(crate::cards::Action::MailboxDisable);
                    cx.notify();
                } else {
                    this.submit_mailbox_save(cx);
                }
            }));

        div()
            .w_full()
            .px(px(16.))
            .pb(px(if has_below { 12. } else { 16. }))
            .child(
                row()
                    .w_full()
                    .p(px(12.))
                    .gap(px(12.))
                    .justify_between()
                    .rounded(px(record_radius))
                    .bg(p.paper)
                    .border_1()
                    .border_color(p.line)
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(6.))
                            .child(
                                row()
                                    .flex_wrap()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .text_size(px(BASE))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.ink)
                                            .child(provider_name),
                                    )
                                    .child(badge(mb_phase_badge_text, mb_phase_badge_tone, p))
                                    .when(mb.enabled, |r| {
                                        r.child(badge(
                                            if en {
                                                format!("{} pending", mb.pending_ops)
                                            } else {
                                                format!("待上传 {} 条", mb.pending_ops)
                                            },
                                            BadgeTone::Neutral,
                                            p,
                                        ))
                                    }),
                            )
                            .child(
                                row()
                                    .flex_wrap()
                                    .gap(px(6.))
                                    .when_some(bucket_chip, |r, chip| {
                                        r.child(record_chip(chip, p.ink))
                                    })
                                    .child(record_chip(policy_chip, p.muted))
                                    .child(record_chip(
                                        if mb.configured {
                                            tr(en, "钥匙串凭据已保存", "Keyring credentials saved")
                                                .to_owned()
                                        } else {
                                            tr(en, "待补充凭据", "Credentials missing").to_owned()
                                        },
                                        if mb.configured { p.success } else { p.warning },
                                    )),
                            ),
                    )
                    .child(
                        row()
                            .flex_none()
                            .gap(px(6.))
                            .child(
                                glass_button(
                                    "mb-sync-now",
                                    tr(en, "立即同步", "Sync now"),
                                    ButtonVariant::Secondary,
                                    !mb.enabled || !this.settings.sync_enabled || this.mb_busy,
                                    p,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.mb_busy = true;
                                        let _ =
                                            this.actions.send(crate::cards::Action::MailboxSyncNow);
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(mb_switch)
                            .child(
                                glass_button(
                                    "mb-edit-toggle",
                                    if this.mb_editor_open {
                                        tr(en, "收起", "Collapse")
                                    } else {
                                        tr(en, "编辑", "Edit")
                                    },
                                    ButtonVariant::Secondary,
                                    false,
                                    p,
                                )
                                .on_click(cx.listener(
                                    |this, _, w, cx| {
                                        if this.mb_editor_open {
                                            this.mb_editor_open = false;
                                            this.reset_mailbox_editor_from_settings(w, cx);
                                        } else {
                                            this.mb_editor_open = true;
                                            this.mb_clear_confirm = false;
                                            this.mb_test_msg = None;
                                            cx.notify();
                                        }
                                    },
                                )),
                            )
                            .child(
                                glass_icon_button(
                                    "mb-clear-btn",
                                    DELETE02,
                                    tr(en, "清除", "Clear"),
                                    ButtonVariant::Destructive,
                                    this.mb_busy,
                                    p,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.mb_clear_confirm = !this.mb_clear_confirm;
                                        cx.notify();
                                    },
                                )),
                            ),
                    ),
            )
    });

    let mb_clear_confirm_bar = (mb_configured && this.mb_clear_confirm).then(|| {
        div()
            .w_full()
            .px(px(16.))
            .pb(px(12.))
            .child(
                row()
                    .w_full()
                    .p(px(12.))
                    .gap(px(10.))
                    .justify_between()
                    .rounded(px(CONTROL))
                    .bg(p.paper)
                    .border_1()
                    .border_color(p.danger)
                    .child(
                        row()
                            .flex_1()
                            .min_w_0()
                            .gap(px(8.))
                            .child(svg_icon(ALERT_CIRCLE, 16.).text_color(p.danger))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(12.))
                                    .line_height(px(16.))
                                    .text_color(p.ink)
                                    .child(tr(
                                        en,
                                        "确认清除本地信箱配置与系统钥匙串中的凭据？云端已上传的加密批次不会被删除。",
                                        "Clear local mailbox config and OS keyring credentials? Cloud data will not be deleted.",
                                    )),
                            ),
                    )
                    .child(
                        row()
                            .flex_none()
                            .gap(px(6.))
                            .child(
                                glass_button(
                                    "mb-clear-cancel",
                                    tr(en, "取消", "Cancel"),
                                    ButtonVariant::Secondary,
                                    this.mb_busy,
                                    p,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.mb_clear_confirm = false;
                                    cx.notify();
                                })),
                            )
                            .child(
                                glass_button(
                                    "mb-clear-confirm",
                                    tr(en, "确认清除", "Confirm clear"),
                                    ButtonVariant::Destructive,
                                    this.mb_busy,
                                    p,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.mb_busy = true;
                                    this.mb_clear_confirm = false;
                                    let _ = this.actions.send(
                                        crate::cards::Action::MailboxClearCredentials,
                                    );
                                    cx.notify();
                                })),
                            ),
                    ),
            )
    });

    let mb_error_banner = mb_configured
        .then(|| mb.last_error_code.clone())
        .flatten()
        .map(|code| {
            let danger = mb.phase == MailboxRunPhase::CircuitBroken;
            let accent = if danger { p.danger } else { p.warning };
            div()
                .w_full()
                .px(px(16.))
                .pb(px(if this.mb_editor_open { 12. } else { 16. }))
                .child(
                    row()
                        .w_full()
                        .p(px(12.))
                        .gap(px(10.))
                        .justify_between()
                        .rounded(px(CONTROL))
                        .bg(p.paper)
                        .border_1()
                        .border_color(accent)
                        .child(
                            row()
                                .flex_1()
                                .min_w_0()
                                .items_start()
                                .gap(px(8.))
                                .child(
                                    svg_icon(if danger { ALERT_CIRCLE } else { SHIELD01 }, 16.)
                                        .mt(px(1.))
                                        .text_color(accent),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(12.))
                                        .line_height(px(16.))
                                        .text_color(if danger { p.danger } else { p.muted })
                                        .child(mailbox_error_text(&code, en)),
                                ),
                        )
                        .child(
                            glass_button(
                                "mb-fix-creds",
                                tr(en, "修改凭据", "Fix credentials"),
                                ButtonVariant::Secondary,
                                false,
                                p,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.mb_editor_open = true;
                                this.mb_clear_confirm = false;
                                cx.notify();
                            })),
                        ),
                )
        });

    let mb_editor_section = this.mb_editor_open.then(|| {
        let mb_provider_ctrl = segmented_rail(p)
            .child(
                segmented_item(
                    "mb-prov-r2",
                    "Cloudflare R2",
                    this.mb_provider == MailboxProviderSetting::R2,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.mb_provider = MailboxProviderSetting::R2;
                    this.mb_test_msg = None;
                    cx.notify();
                })),
            )
            .child(
                segmented_item(
                    "mb-prov-s3",
                    tr(en, "自定义 S3", "Custom S3"),
                    this.mb_provider == MailboxProviderSetting::CustomS3,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.mb_provider = MailboxProviderSetting::CustomS3;
                    this.mb_test_msg = None;
                    cx.notify();
                })),
            );

        let mb_field = |label: &'static str, input: &Entity<gpui_component::input::InputState>| {
            col()
                .flex_1()
                .min_w_0()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(SMALL))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.ink)
                        .child(label),
                )
                .child(
                    field_box(p).w_full().child(
                        div().flex_1().min_w_0().child(
                            Input::new(input)
                                .appearance(false)
                                .bordered(false)
                                .text_size(px(12.)),
                        ),
                    ),
                )
        };

        type ToggleSecretFn =
            Box<dyn Fn(&mut SettingsWindow, &ClickEvent, &mut Window, &mut Context<SettingsWindow>)>;

        let secret_field = |id: &'static str,
                            label: &'static str,
                            input: &Entity<gpui_component::input::InputState>,
                            shown: bool,
                            toggle: ToggleSecretFn| {
            col()
                .flex_1()
                .min_w_0()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(SMALL))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.ink)
                        .child(label),
                )
                .child(
                    row()
                        .w_full()
                        .gap(px(6.))
                        .child(
                            field_box(p).flex_1().min_w_0().child(
                                div().flex_1().min_w_0().child(
                                    Input::new(input)
                                        .appearance(false)
                                        .bordered(false)
                                        .text_size(px(12.)),
                                ),
                            ),
                        )
                        .child(
                            row()
                                .id(id)
                                .flex_none()
                                .size(px(32.))
                                .justify_center()
                                .rounded(px(CONTROL))
                                .bg(p.paper)
                                .border_1()
                                .border_color(p.edge)
                                .cursor_pointer()
                                .hover(move |s| s.bg(p.hover).border_color(p.brand))
                                .active(move |s| s.bg(p.pressed).mt(px(0.5)).opacity(0.92))
                                .child(
                                    svg_icon(if shown { VIEW_OFF } else { VIEW_ICON }, 15.)
                                        .text_color(p.ink),
                                )
                                .on_click(
                                    cx.listener(move |this, ev, w, cx| toggle(this, ev, w, cx)),
                                ),
                        ),
                )
        };

        let mb_retention_ctrl =
            segmented_rail(p).children(ALLOWED_MAILBOX_RETENTION_DAYS.into_iter().map(|days| {
                let label = if en {
                    format!("{days} days")
                } else {
                    format!("{days} 天")
                };
                segmented_item(
                    ("mb-ret", days as usize),
                    label,
                    this.mb_retention_days == days,
                    false,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.mb_retention_days = days;
                    cx.notify();
                }))
            }));

        let mb_poll_ctrl =
            segmented_rail(p).children(ALLOWED_MAILBOX_POLL_SECS.into_iter().map(|secs| {
                let label = format_mailbox_poll_interval(secs, en);
                segmented_item(
                    ("mb-poll", secs as usize),
                    label,
                    this.mb_poll_secs == secs,
                    false,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.mb_poll_secs = secs;
                    cx.notify();
                }))
            }));

        let mb_sync_cfg_switch = this
            .render_animated_switch("mb-sync-cfg", this.mb_sync_config, false, p, cx)
            .on_click(cx.listener(|this, _, _, cx| {
                this.mb_sync_config = !this.mb_sync_config;
                cx.notify();
            }));

        col()
            .w_full()
            .child(
                col()
                    .w_full()
                    .p(px(16.))
                    .gap(px(12.))
                    .border_t_1()
                    .border_color(p.line)
                    .child(
                        row()
                            .w_full()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(BASE))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.ink)
                                    .child(tr(en, "存储后端", "Storage backend")),
                            )
                            .child(mb_provider_ctrl),
                    )
                    .child(alert_banner(
                        Some(tr(en, "最小权限安全提醒", "Least-privilege token recommended").into()),
                        tr(
                            en,
                            "请创建仅限单个专用 Bucket 的「Object Read & Write」最小权限 API Token；凭据仅存入系统钥匙串，绝不写入 SQLite。",
                            "Use a single-bucket Object Read & Write API token; keys stay in OS keyring only.",
                        )
                        .into(),
                        false,
                        p,
                    ))
                    .when(this.mb_provider == MailboxProviderSetting::R2, |v| {
                        v.child(
                            row()
                                .w_full()
                                .gap(px(12.))
                                .child(mb_field("Cloudflare Account ID", &this.mb_account_id_input))
                                .child(mb_field(
                                    tr(en, "存储桶名称（Bucket）", "Bucket"),
                                    &this.mb_bucket_input,
                                )),
                        )
                    })
                    .when(this.mb_provider == MailboxProviderSetting::CustomS3, |v| {
                        v.child(mb_field(
                            tr(en, "公网 HTTPS 端点（Endpoint）", "HTTPS Endpoint"),
                            &this.mb_endpoint_input,
                        ))
                        .child(
                            row()
                                .w_full()
                                .gap(px(12.))
                                .child(mb_field(
                                    tr(en, "区域（Region）", "Region"),
                                    &this.mb_region_input,
                                ))
                                .child(mb_field(
                                    tr(en, "存储桶名称（Bucket）", "Bucket"),
                                    &this.mb_bucket_input,
                                )),
                        )
                    })
                    .child(
                        row()
                            .w_full()
                            .gap(px(12.))
                            .child(secret_field(
                                "mb-ak-eye",
                                "Access Key ID",
                                &this.mb_ak_input,
                                this.mb_show_ak,
                                Box::new(|this, _, w, cx| {
                                    this.mb_show_ak = !this.mb_show_ak;
                                    let masked = !this.mb_show_ak;
                                    this.mb_ak_input
                                        .update(cx, |inp, cx| inp.set_masked(masked, w, cx));
                                    cx.notify();
                                }),
                            ))
                            .child(secret_field(
                                "mb-sk-eye",
                                "Secret Access Key",
                                &this.mb_sk_input,
                                this.mb_show_sk,
                                Box::new(|this, _, w, cx| {
                                    this.mb_show_sk = !this.mb_show_sk;
                                    let masked = !this.mb_show_sk;
                                    this.mb_sk_input
                                        .update(cx, |inp, cx| inp.set_masked(masked, w, cx));
                                    cx.notify();
                                }),
                            )),
                    )
                    .child(mb_field(
                        tr(en, "对象前缀（Prefix，可选）", "Object prefix (optional)"),
                        &this.mb_prefix_input,
                    ))
                    .when(mb.configured, |v| {
                        v.child(
                            div()
                                .text_size(px(12.))
                                .text_color(p.muted)
                                .child(tr(
                                    en,
                                    "系统钥匙串中已存有凭据，两项密钥留空即可沿用。",
                                    "Credentials already saved in OS keyring; leave blank to reuse.",
                                )),
                        )
                    }),
            )
            .child(setting_row(
                tr(en, "云端保留天数", "Cloud retention"),
                Some(
                    tr(
                        en,
                        "自动清理超过保留天数的云端旧批次。",
                        "Auto-prune expired encrypted batches in bucket.",
                    )
                    .into(),
                ),
                mb_retention_ctrl,
                false,
                p,
            ))
            .child(setting_row(
                tr(en, "后台检查间隔", "Check interval"),
                None,
                mb_poll_ctrl,
                false,
                p,
            ))
            .child(setting_row(
                tr(
                    en,
                    "将信箱配置加密同步到已配对设备",
                    "Sync mailbox config to paired devices",
                ),
                Some(
                    tr(
                        en,
                        "保存后与在线受信设备双向加密同步配置、凭据和启停状态。",
                        "After saving, exchange settings, credentials and status with online trusted peers over E2E encryption.",
                    )
                    .into(),
                ),
                mb_sync_cfg_switch,
                false,
                p,
            ))
            .child(
                col()
                    .w_full()
                    .p(px(16.))
                    .gap(px(10.))
                    .border_t_1()
                    .border_color(p.line)
                    .when_some(this.mb_test_msg.clone(), |v, (is_err, msg)| {
                        v.child(
                            div()
                                .text_size(px(12.))
                                .text_color(if is_err { p.danger } else { p.success })
                                .child(msg),
                        )
                    })
                    .child(
                        row()
                            .w_full()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                row()
                                    .gap(px(8.))
                                    .child(
                                        glass_button(
                                            "mb-test-btn",
                                            if this.mb_busy {
                                                tr(en, "测试中…", "Testing…")
                                            } else {
                                                tr(en, "测试连接", "Test connection")
                                            },
                                            ButtonVariant::Secondary,
                                            this.mb_busy,
                                            p,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.submit_mailbox_test(cx);
                                        })),
                                    )
                                    .child(
                                        glass_button(
                                            "mb-save-btn",
                                            tr(en, "保存并启用", "Save & enable"),
                                            ButtonVariant::Primary,
                                            this.mb_busy,
                                            p,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.submit_mailbox_save(cx);
                                        })),
                                    ),
                            )
                            .child(
                                glass_button(
                                    "mb-editor-cancel",
                                    tr(en, "取消", "Cancel"),
                                    ButtonVariant::Ghost,
                                    this.mb_busy,
                                    p,
                                )
                                .on_click(cx.listener(|this, _, w, cx| {
                                    this.mb_editor_open = false;
                                    this.reset_mailbox_editor_from_settings(w, cx);
                                })),
                            ),
                    ),
            )
    });

    let mailbox_card = glass_card(p)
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
                                        .text_size(px(BASE))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.ink)
                                        .child(tr(en, "离线加密信箱", "Offline encrypted mailbox")),
                                )
                                .child(badge(mb_header_badge_text, mb_header_badge_tone, p)),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .line_height(px(16.))
                                .text_color(p.muted)
                                .child(tr(
                                    en,
                                    "两台设备错峰开关机时，通过私有 Cloudflare R2 或 S3 中转端到端加密剪贴历史。凭据仅存于系统钥匙串。",
                                    "Relay E2E encrypted clipboard history via private R2 or S3. Credentials stay in OS keyring.",
                                )),
                        ),
                )
                .when(!mb_configured, |r| {
                    r.child(
                        glass_button(
                            "mb-configure-toggle",
                            if this.mb_editor_open {
                                tr(en, "收起", "Collapse")
                            } else {
                                tr(en, "+ 配置信箱", "+ Configure")
                            },
                            if this.mb_editor_open {
                                ButtonVariant::Ghost
                            } else {
                                ButtonVariant::Primary
                            },
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _, w, cx| {
                            if this.mb_editor_open {
                                this.mb_editor_open = false;
                                this.reset_mailbox_editor_from_settings(w, cx);
                            } else {
                                this.mb_editor_open = true;
                                this.mb_test_msg = None;
                                cx.notify();
                            }
                        })),
                    )
                }),
        )
        .when_some(mb_record_card, |v, card| v.child(card))
        .when_some(mb_clear_confirm_bar, |v, bar| v.child(bar))
        .when_some(mb_error_banner, |v, banner| v.child(banner))
        .when_some(mb_editor_section, |v, editor| v.child(editor));

    col()
        .w_full()
        .gap(px(14.))
        .child(heading)
        .child(
            col()
                .w_full()
                .gap(px(8.))
                .child(section_title(tr(en, "常规", "General"), p))
                .child(general_card),
        )
        .child(
            col()
                .w_full()
                .gap(px(8.))
                .child(devices_header)
                .when_some(pair_panel, |v, panel| v.child(panel))
                .child(devices_card),
        )
        .child(
            col()
                .w_full()
                .gap(px(8.))
                .child(section_title(
                    tr(en, "内容与附件", "Content & attachments"),
                    p,
                ))
                .child(content_card),
        )
        .child(
            col()
                .w_full()
                .gap(px(8.))
                .child(section_title(
                    tr(en, "网络与连接", "Network & connection"),
                    p,
                ))
                .child(network_card),
        )
        .child(
            col()
                .w_full()
                .gap(px(8.))
                .child(section_title(
                    tr(
                        en,
                        "离线加密信箱（Cloudflare R2 / 自定义 S3）",
                        "Offline encrypted mailbox",
                    ),
                    p,
                ))
                .child(mailbox_card),
        )
}

#[cfg(test)]
mod tests {
    use super::{
        MailboxViewState, format_mailbox_record_summary, mailbox_is_configured,
        resolve_mailbox_view_state,
    };
    use crate::settings_model::{
        GpuiSettings, MailboxProviderSetting, MailboxRunPhase, MailboxStatusSnapshot,
    };

    #[test]
    fn resolve_mailbox_view_state_covers_all_states() {
        assert_eq!(
            resolve_mailbox_view_state(false, false, MailboxRunPhase::Disabled),
            MailboxViewState::Unconfigured
        );
        assert_eq!(
            resolve_mailbox_view_state(false, true, MailboxRunPhase::Idle),
            MailboxViewState::Unconfigured
        );
        assert_eq!(
            resolve_mailbox_view_state(true, false, MailboxRunPhase::Disabled),
            MailboxViewState::Paused
        );
        assert_eq!(
            resolve_mailbox_view_state(true, false, MailboxRunPhase::Idle),
            MailboxViewState::Paused
        );
        assert_eq!(
            resolve_mailbox_view_state(true, true, MailboxRunPhase::Disabled),
            MailboxViewState::Paused
        );
        assert_eq!(
            resolve_mailbox_view_state(true, true, MailboxRunPhase::Idle),
            MailboxViewState::Ready
        );
        assert_eq!(
            resolve_mailbox_view_state(true, true, MailboxRunPhase::Syncing),
            MailboxViewState::Syncing
        );
        assert_eq!(
            resolve_mailbox_view_state(true, true, MailboxRunPhase::Backoff),
            MailboxViewState::Backoff
        );
        assert_eq!(
            resolve_mailbox_view_state(true, true, MailboxRunPhase::CircuitBroken),
            MailboxViewState::CircuitBroken
        );
    }

    #[test]
    fn mailbox_is_configured_checks_keyring_or_non_empty_bucket() {
        let mut mb = MailboxStatusSnapshot::default();
        let mut settings = GpuiSettings::default_for(true);

        assert!(!mailbox_is_configured(&mb, &settings));

        settings.mailbox_bucket = Some("   ".to_owned());
        assert!(!mailbox_is_configured(&mb, &settings));

        settings.mailbox_bucket = Some("orava-mailbox".to_owned());
        assert!(mailbox_is_configured(&mb, &settings));

        settings.mailbox_bucket = None;
        mb.configured = true;
        assert!(mailbox_is_configured(&mb, &settings));
    }

    #[test]
    fn format_mailbox_record_summary_redacts_sensitive_fields() {
        let (provider_zh, detail_zh) = format_mailbox_record_summary(
            MailboxProviderSetting::R2,
            Some("orava-prod"),
            30,
            60,
            false,
        );
        assert_eq!(provider_zh, "Cloudflare R2");
        assert_eq!(detail_zh, "Bucket: orava-prod · 保留 30 天 · 每 60 秒检查");

        let (provider_en, detail_en) = format_mailbox_record_summary(
            MailboxProviderSetting::CustomS3,
            Some("my-s3-bucket"),
            7,
            180,
            true,
        );
        assert_eq!(provider_en, "Custom S3");
        assert_eq!(detail_en, "Bucket: my-s3-bucket · Retain 7d · Every 3 min");

        let (_, detail_no_bucket) =
            format_mailbox_record_summary(MailboxProviderSetting::R2, Some("  "), 14, 300, false);
        assert_eq!(detail_no_bucket, "保留 14 天 · 每 5 分钟检查");

        for combined in [
            format!("{provider_zh} {detail_zh}"),
            format!("{provider_en} {detail_en}"),
            detail_no_bucket,
        ] {
            for forbidden in [
                "account_id",
                "Account ID",
                "endpoint",
                "https://",
                "prefix",
                "orava/",
                "access_key",
                "AKIA",
                "secret_key",
                "Secret",
            ] {
                assert!(
                    !combined.contains(forbidden),
                    "summary must not expose sensitive info `{forbidden}`: {combined}"
                );
            }
        }
    }
}
