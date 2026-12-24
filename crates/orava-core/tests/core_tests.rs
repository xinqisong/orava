use std::cmp::Ordering;
use std::collections::HashSet;
use std::str::FromStr;
use std::sync::mpsc;

use orava_core::{
    CaptureContext, CaptureOutcome, CapturePolicy, ClipId, ClipSummary, ClipboardSink,
    ClipboardSource, ContentHash, DeviceId, EchoGuard, FakeClipboard, Format, Hlc, HlcClock,
    HlcError, Kind, MAX_LOGICAL, MAX_PHYSICAL_MS, Paster, PlatformError, RawClip,
    RetentionCandidate, RetentionPolicy, SkipReason, compare_lww, compute_primary_hash, prepare,
    select_evictions,
};
use proptest::prelude::*;

fn test_device(byte: u8) -> DeviceId {
    DeviceId::from_bytes([byte; 32])
}

fn raw_text(content: &str, now_ms: u64) -> RawClip {
    RawClip {
        formats: vec![Format::text(content)],
        source_app: Some("Code.exe".to_owned()),
        is_sensitive: false,
        captured_at_ms: now_ms,
    }
}

#[test]
fn prepare_skips_all_expected_reasons() {
    let policy = CapturePolicy {
        ignored_apps: vec!["1Password".to_owned(), "KeePassXC.exe".to_owned()],
        max_clip_bytes: 32,
        max_preview_chars: 128,
    };
    let mut ctx = CaptureContext::new(test_device(1)).with_policy(policy);

    // 1. Sensitive
    let mut sensitive = raw_text("my-secret-password", 1_000);
    sensitive.is_sensitive = true;
    assert_eq!(
        prepare(sensitive, &mut ctx),
        CaptureOutcome::Skip(SkipReason::Sensitive)
    );

    // 2. IgnoredApp（忽略大小写并兼容 .exe）
    let mut ignored_1 = raw_text("otp 123456", 1_001);
    ignored_1.source_app = Some("  1password.EXE ".to_owned());
    assert_eq!(
        prepare(ignored_1, &mut ctx),
        CaptureOutcome::Skip(SkipReason::IgnoredApp)
    );

    let mut ignored_2 = raw_text("db key", 1_002);
    ignored_2.source_app = Some("keepassxc".to_owned());
    assert_eq!(
        prepare(ignored_2, &mut ctx),
        CaptureOutcome::Skip(SkipReason::IgnoredApp)
    );

    // 3. Empty（无格式 / 零字节 / 纯空白）
    let no_formats = RawClip {
        formats: vec![],
        source_app: None,
        is_sensitive: false,
        captured_at_ms: 1_003,
    };
    assert_eq!(
        prepare(no_formats, &mut ctx),
        CaptureOutcome::Skip(SkipReason::Empty)
    );

    let zero_bytes = RawClip {
        formats: vec![Format::new("text/plain", vec![])],
        source_app: None,
        is_sensitive: false,
        captured_at_ms: 1_004,
    };
    assert_eq!(
        prepare(zero_bytes, &mut ctx),
        CaptureOutcome::Skip(SkipReason::Empty)
    );

    assert_eq!(
        prepare(raw_text("   \r\n\t  ", 1_005), &mut ctx),
        CaptureOutcome::Skip(SkipReason::Empty)
    );

    // 4. TooLarge
    let too_large = raw_text("012345678901234567890123456789012", 1_006);
    assert_eq!(
        prepare(too_large, &mut ctx),
        CaptureOutcome::Skip(SkipReason::TooLarge {
            size: 33,
            limit: 32,
        })
    );

    // 5. Echo
    let echoed = raw_text("hello echo", 2_000);
    let hash = compute_primary_hash(&echoed.formats).unwrap();
    ctx.echo_guard.remember(hash, 1_900);
    assert_eq!(
        prepare(echoed, &mut ctx),
        CaptureOutcome::Skip(SkipReason::Echo)
    );

    // 6. ClockError（极端越界时间戳不 panic）
    let overflow_ts = raw_text("bad ts", MAX_PHYSICAL_MS + 1);
    assert_eq!(
        prepare(overflow_ts, &mut ctx),
        CaptureOutcome::Skip(SkipReason::ClockError(HlcError::PhysicalOverflow(
            MAX_PHYSICAL_MS + 1
        )))
    );
}

#[test]
fn prepare_normalizes_line_endings_and_whitespace_for_dedup_hash() {
    let mut ctx = CaptureContext::new(test_device(1));

    let CaptureOutcome::New(a) = prepare(raw_text("line1\r\nline2\rline3", 1_000), &mut ctx) else {
        panic!("expected New");
    };
    let CaptureOutcome::New(b) = prepare(raw_text("  line1\nline2\nline3 \t\n", 1_001), &mut ctx)
    else {
        panic!("expected New");
    };

    assert_eq!(a.content_hash, b.content_hash);
    assert_eq!(a.preview_text, "line1\nline2\nline3");
    assert_eq!(a.kind, Kind::Text);
    assert!(b.created_hlc > a.created_hlc);
}

#[test]
fn prepare_classifies_kinds_and_preserves_raw_html() {
    let mut ctx = CaptureContext::new(test_device(2));

    // Color
    for color in [
        "#fff",
        "#C25A2B",
        "#12345678",
        "rgb(10, 20, 30)",
        "oklch(0.58 0.16 45 / 0.5)",
    ] {
        let CaptureOutcome::New(clip) = prepare(raw_text(color, 1_000), &mut ctx) else {
            panic!("expected New for {color}");
        };
        assert_eq!(clip.kind, Kind::Color, "failed on {color}");
    }

    // Link
    for url in [
        "https://github.com/xinqisong/orava",
        "http://localhost:1420/windows/panel/index.html",
        "https://[::1]:8080/health",
    ] {
        let CaptureOutcome::New(clip) = prepare(raw_text(url, 2_000), &mut ctx) else {
            panic!("expected New for {url}");
        };
        assert_eq!(clip.kind, Kind::Link, "failed on {url}");
    }

    // 非合法 URL 归为普通文本（含多字节 UTF-8 边界回归用例）
    for non_url in [
        "https://example.com has space",
        "https://nodot",
        "ftp://example.com",
        "AaAA0一",
    ] {
        let CaptureOutcome::New(clip) = prepare(raw_text(non_url, 2_500), &mut ctx) else {
            panic!("expected New for {non_url}");
        };
        assert_eq!(clip.kind, Kind::Text, "unexpected kind for {non_url}");
    }

    // RichText：保留 HTML 原文，优先用 text/plain 生成预览
    let rich_raw = RawClip {
        formats: vec![
            Format::html("<p>Hello <b>Orava</b></p>"),
            Format::text("Hello Orava"),
        ],
        source_app: Some("Chrome".to_owned()),
        is_sensitive: false,
        captured_at_ms: 3_000,
    };
    let CaptureOutcome::New(rich) = prepare(rich_raw, &mut ctx) else {
        panic!("expected RichText");
    };
    assert_eq!(rich.kind, Kind::RichText);
    assert_eq!(rich.preview_text, "Hello Orava");
    assert_eq!(rich.formats[0].bytes, b"<p>Hello <b>Orava</b></p>");

    // 仅有 HTML 时去标签生成纯文本预览
    let html_only = RawClip {
        formats: vec![Format::html("<div>标题 &amp; <b>正文</b></div>")],
        source_app: None,
        is_sensitive: false,
        captured_at_ms: 3_100,
    };
    let CaptureOutcome::New(rich_only) = prepare(html_only, &mut ctx) else {
        panic!("expected RichText");
    };
    assert_eq!(rich_only.kind, Kind::RichText);
    assert_eq!(rich_only.preview_text, "标题 & 正文");

    // Image 优先于附带文本
    let image_raw = RawClip {
        formats: vec![
            Format::text("image.png"),
            Format::new("image/png", vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a]),
        ],
        source_app: Some("SnippingTool".to_owned()),
        is_sensitive: false,
        captured_at_ms: 4_000,
    };
    let CaptureOutcome::New(img) = prepare(image_raw, &mut ctx) else {
        panic!("expected Image");
    };
    assert_eq!(img.kind, Kind::Image);
    assert!(img.preview_text.is_empty());

    // Files（忽略注释行）
    let files_raw = RawClip {
        formats: vec![Format::new(
            "text/uri-list",
            b"# comment\r\nfile:///C:/a.txt\r\nfile:///C:/b.png\r\n".to_vec(),
        )],
        source_app: Some("Explorer".to_owned()),
        is_sensitive: false,
        captured_at_ms: 5_000,
    };
    let CaptureOutcome::New(files) = prepare(files_raw, &mut ctx) else {
        panic!("expected Files");
    };
    assert_eq!(files.kind, Kind::Files);
    assert_eq!(files.preview_text, "file:///C:/a.txt\nfile:///C:/b.png");
}

#[test]
fn prepare_detects_code_before_truncation_and_preserves_editor_formats() {
    let mut ctx = CaptureContext::new(test_device(3));
    ctx.policy.max_preview_chars = 8;
    let source = "// 示例\r\nctx.store.insert(clip).await?;";
    for extra in [
        None,
        Some(Format::html("<pre><span>pub</span> fn load()</pre>")),
        Some(Format::new("text/rtf", br"{\rtf1 pub fn load()}".to_vec())),
    ] {
        let mut raw = raw_text(source, 1_000);
        raw.formats.extend(extra);
        let formats = raw.formats.clone();
        let CaptureOutcome::New(clip) = prepare(raw, &mut ctx) else {
            panic!("expected code");
        };
        assert_eq!(clip.kind, Kind::Code);
        assert_eq!(clip.preview_text, "// 示例\nct…");
        assert_eq!(clip.formats, formats);
        let primary = if formats.len() == 2 {
            ContentHash::compute(&formats[1].bytes)
        } else {
            ContentHash::compute(source.replace("\r\n", "\n").as_bytes())
        };
        assert_eq!(clip.content_hash, primary);
        assert_eq!(compute_primary_hash(&formats), Some(primary));
    }
}

#[test]
fn prepare_distinguishes_code_from_notes_copied_in_the_same_editor() {
    let mut ctx = CaptureContext::new(test_device(3));
    for source in [
        "fn main() {}",
        "pub(crate) async fn load() -> Result<(), Error> {\n    Ok(())\n}",
        "use std::collections::HashMap;",
        "let mut entries: Vec<_> = iter.collect();",
        "#[derive(Clone)]\npub struct Entry {\n    id: u32,\n}",
        "impl Default for Entry {\n    // ...\n}",
        "println!(\"Hello, world!\");",
        "match value {\n    Some(x) => x,\n    None => 0,\n}",
        "const MAX_SIZE: usize = 512;",
        "if let Some(id) = selected {\r\n    open(id);\r\n}",
        "while let Ok(item) = rx.recv() { work(item) }",
        "#[tauri::command]",
        "if raw.is_sensitive {\n    return CaptureOutcome::Skip(SkipReason::Sensitive);\n}",
        "self.queue.push_back(item);",
        "ctx.store.insert(clip).await?;",
        "let current = items\n    .iter()\n    .collect::<Vec<_>>();",
        "save_record(item);",
        "#[derive(Debug, Clone)]",
        "let n = 42; // example",
        "Some(clip) => Ok(clip),\nNone => Err(Error::NotFound),",
        "System.out.println(42);",
        "const double = (x) => x * 2",
    ] {
        let CaptureOutcome::New(clip) = prepare(raw_text(source, 1_000), &mut ctx) else {
            panic!("expected code");
        };
        assert_eq!(clip.kind, Kind::Code, "{source}");
    }
    for prose in [
        "今天要看 Rust 的 fn main() 和 let 语句。",
        "please use std::collections::HashMap; thanks",
        "let me know when x = 2;",
        "use this link; it's helpful",
        "meeting notes (draft);\n- [ ] review {name}\n- [ ] remind @dev",
        "D:\\code\\Kopio\\crates\\orava-core\\src\\capture.rs",
        "fn key (keyboard shortcut)",
        "call support (urgent);",
        "打开设置（重试）；然后检查网络。",
        "Rust 支持 self.queue.push_back(item);",
        "notes: status = ready; // internal",
        "登记 9:00 => 签到，10:00 => 离开",
        "#[work items]",
        "notes (draft);",
        "notes(draft);",
        "备注(重要);",
        "meeting at 9:00; call foo.bar();",
        "https://example.org/push(item); and docs",
        "2026-12-13 INFO crate::store: loaded {count: 3}",
    ] {
        let CaptureOutcome::New(clip) = prepare(raw_text(prose, 2_000), &mut ctx) else {
            panic!("expected text");
        };
        assert_eq!(clip.kind, Kind::Text, "{prose}");
    }
}

#[test]
fn prepare_truncates_multibyte_preview_safely() {
    let policy = CapturePolicy {
        max_preview_chars: 5,
        ..CapturePolicy::default()
    };
    let mut ctx = CaptureContext::new(test_device(1)).with_policy(policy);
    let CaptureOutcome::New(clip) = prepare(raw_text("松鼠Orava你好世界", 1_000), &mut ctx)
    else {
        panic!("expected New");
    };
    assert_eq!(clip.preview_text, "松鼠Ora…");
}

#[test]
fn debug_formatting_redacts_clipboard_payloads() {
    let secret = "SUPER_SECRET_PASSWORD_999";
    let raw = raw_text(secret, 1_000);
    assert!(!format!("{raw:?}").contains(secret));

    let mut ctx = CaptureContext::new(test_device(1));
    let CaptureOutcome::New(prepared) = prepare(raw, &mut ctx) else {
        panic!("expected New");
    };
    assert!(!format!("{prepared:?}").contains(secret));

    let summary = ClipSummary {
        id: prepared.id,
        kind: prepared.kind,
        preview_text: prepared.preview_text.clone(),
        source_app: prepared.source_app.clone(),
        created_hlc: prepared.created_hlc,
        sort_hlc: prepared.created_hlc,
        total_size: prepared.total_size,
        pinned: false,
        title: Some("SECRET_TITLE_999".to_owned()),
        board: Some("SECRET_BOARD_999".to_owned()),
        sensitive: false,
    };
    let summary_dbg = format!("{summary:?}");
    assert!(!summary_dbg.contains(secret));
    assert!(!summary_dbg.contains("SECRET_TITLE_999"));
    assert!(!summary_dbg.contains("SECRET_BOARD_999"));
}

#[test]
fn echo_guard_respects_ttl_and_lru_capacity() {
    let mut guard = EchoGuard::new(2, 1_000);
    let h1 = ContentHash::compute(b"one");
    let h2 = ContentHash::compute(b"two");
    let h3 = ContentHash::compute(b"three");

    guard.remember(h1, 100);
    assert!(guard.is_echo(&h1, 100));
    assert!(guard.is_echo(&h1, 1_100)); // 恰好在 TTL 边界内
    assert!(!guard.is_echo(&h1, 1_101)); // 超过 TTL 过期

    // LRU 容量上限 2：插入 h1, h2 后再插入 h3 会淘汰最旧的 h1
    guard.remember(h1, 2_000);
    guard.remember(h2, 2_010);
    guard.remember(h3, 2_020);
    assert!(!guard.is_echo(&h1, 2_030));
    assert!(guard.is_echo(&h2, 2_030));
    assert!(guard.is_echo(&h3, 2_030));

    // 重新登记已存在条目会刷新时间戳与顺序
    guard.remember(h2, 2_500);
    guard.remember(h1, 2_510);
    assert!(!guard.is_echo(&h3, 2_520));
    assert!(guard.is_echo(&h2, 2_520));
    assert!(guard.is_echo(&h1, 2_520));
}

#[test]
fn hlc_handles_backwards_clock_observe_drift_and_lww() {
    let mut clock = HlcClock::default();

    let t1 = clock.tick(1_000).unwrap();
    assert_eq!((t1.physical_ms(), t1.logical()), (1_000, 0));

    // 同毫秒递增逻辑计数
    let t2 = clock.tick(1_000).unwrap();
    assert_eq!((t2.physical_ms(), t2.logical()), (1_000, 1));

    // 时钟回拨时仍严格单调
    let t3 = clock.tick(900).unwrap();
    assert_eq!((t3.physical_ms(), t3.logical()), (1_000, 2));
    assert!(t3 > t2 && t2 > t1);

    // 吸收略超前的远端 HLC
    let remote = Hlc::new(1_500, 7).unwrap();
    let t4 = clock.observe(remote, 1_200).unwrap();
    assert_eq!((t4.physical_ms(), t4.logical()), (1_500, 8));
    assert!(t4 > remote && t4 > t3);

    // 拒绝超出漂移上限的远端 HLC
    let far_future = Hlc::new(100_000, 0).unwrap();
    let err = clock.observe(far_future, 1_200).unwrap_err();
    assert!(matches!(err, HlcError::ExcessiveDrift { .. }));

    // 逻辑计数器溢出保护
    let mut saturated = HlcClock::new(Hlc::new(5_000, MAX_LOGICAL).unwrap());
    assert_eq!(
        saturated.tick(5_000),
        Err(HlcError::LogicalOverflow(MAX_LOGICAL + 1))
    );

    // SQLite i64 往返与非法负数校验
    assert_eq!(Hlc::from_i64(t4.to_i64()).unwrap(), t4);
    assert_eq!(Hlc::from_i64(-1), Err(HlcError::NegativeRaw(-1)));

    // LWW 比较：HLC 相同则比较 DeviceId
    let dev_a = test_device(1);
    let dev_b = test_device(2);
    assert_eq!(compare_lww(t4, dev_a, t4, dev_b), Ordering::Less);
    assert_eq!(compare_lww(t4, dev_a, t3, dev_b), Ordering::Greater);
}

#[test]
fn retention_never_evicts_pinned_and_applies_age_and_count() {
    let now = 10_000;
    let mk = |ms: u64, pinned: bool| RetentionCandidate {
        id: ClipId::new_v7(ms),
        sort_hlc: Hlc::new(ms, 0).unwrap(),
        pinned,
    };

    let pinned_old = mk(100, true);
    let expired = mk(1_000, false);
    let older = mk(7_000, false);
    let newer = mk(8_000, false);
    let newest = mk(9_000, false);

    let policy = RetentionPolicy {
        max_items: Some(2),
        max_age_ms: Some(5_000),
    };

    let evicted = select_evictions(&[pinned_old, expired, older, newer, newest], &policy, now);
    let evicted_set: HashSet<ClipId> = evicted.into_iter().collect();

    assert!(!evicted_set.contains(&pinned_old.id));
    assert!(evicted_set.contains(&expired.id));
    assert!(evicted_set.contains(&older.id));
    assert!(!evicted_set.contains(&newer.id));
    assert!(!evicted_set.contains(&newest.id));
}

#[test]
fn fake_clipboard_implements_all_platform_ports() {
    let fake = FakeClipboard::new();
    let (tx, rx) = mpsc::channel();

    let handle = fake.watch(tx).unwrap();
    assert!(fake.has_watcher());
    assert!(fake.simulate_copy(raw_text("copied", 1_000)));
    let received = rx.recv().unwrap();
    assert_eq!(received.captured_at_ms, 1_000);

    // drop 句柄后自动停止监听
    drop(handle);
    assert!(!fake.has_watcher());
    assert!(!fake.simulate_copy(raw_text("after drop", 2_000)));

    // ClipboardSink & 错误注入
    fake.write(&[Format::text("written")]).unwrap();
    assert_eq!(fake.written_history().len(), 1);
    fake.set_write_error(Some(PlatformError::WriteFailed("busy".to_owned())));
    assert!(matches!(
        fake.write(&[Format::text("fail")]),
        Err(PlatformError::WriteFailed(_))
    ));

    // Paster & 错误注入
    fake.remember_target();
    fake.paste_into_target().unwrap();
    assert_eq!(fake.remember_count(), 1);
    assert_eq!(fake.paste_count(), 1);
    fake.set_paste_error(Some(PlatformError::PermissionDenied(
        "accessibility".to_owned(),
    )));
    assert!(matches!(
        fake.paste_into_target(),
        Err(PlatformError::PermissionDenied(_))
    ));
}

#[test]
fn model_roundtrips_for_hash_clip_id_and_kind() {
    let hash = ContentHash::compute(b"orava");
    assert_eq!(ContentHash::from_hex(&hash.to_hex()), Some(hash));
    assert_eq!(ContentHash::from_hex("not-hex"), None);

    let id = ClipId::new_v7(1_700_000_000_000);
    assert_eq!(ClipId::from_str(&id.to_string()).unwrap(), id);
    assert_eq!(ClipId::from_bytes(*id.as_bytes()), id);

    for kind in [
        Kind::Text,
        Kind::RichText,
        Kind::Link,
        Kind::Image,
        Kind::Files,
        Kind::Color,
        Kind::Code,
    ] {
        assert_eq!(Kind::from_str(kind.as_str()).unwrap(), kind);
    }
    assert!(Kind::from_str("unknown").is_err());
}

proptest! {
    /// 属性 1：任意乱序/回拨物理时间戳序列下，HLC 始终严格单调且与 i64 排序一致。
    #[test]
    fn prop_hlc_monotonic_under_arbitrary_timestamps(
        timestamps in proptest::collection::vec(0u64..1_000_000_000u64, 1..128)
    ) {
        let mut clock = HlcClock::default();
        let mut prev = Hlc::ZERO;
        for ts in timestamps {
            let next = clock.tick(ts).unwrap();
            prop_assert!(next > prev);
            prop_assert!(next.to_i64() > prev.to_i64());
            prop_assert!(next.physical_ms() >= ts);
            prop_assert_eq!(Hlc::from_i64(next.to_i64()).unwrap(), next);
            prev = next;
        }
    }

    /// 属性 2：任意远端 HLC 合并（在漂移范围内）始终严格推进本地与远端因果偏序。
    #[test]
    fn prop_hlc_observe_advances_past_local_and_remote(
        local_pt in 0u64..10_000_000u64,
        local_l in 0u16..1000u16,
        remote_pt in 0u64..10_000_000u64,
        remote_l in 0u16..1000u16,
        now_ms in 0u64..10_000_000u64,
    ) {
        let initial = Hlc::new(local_pt, local_l).unwrap();
        let remote = Hlc::new(remote_pt, remote_l).unwrap();
        let mut clock = HlcClock::new(initial).with_max_drift_ms(None);

        let next = clock.observe(remote, now_ms).unwrap();
        prop_assert!(next > initial);
        prop_assert!(next > remote);
        prop_assert!(next.physical_ms() >= now_ms);
    }

    /// 属性 3：任意非空文本叠加不同换行符（LF/CRLF/CR）与首尾空白后，去重哈希完全一致。
    #[test]
    fn prop_text_normalization_produces_identical_dedup_hash(
        lines in proptest::collection::vec("[a-zA-Z0-9_\\u{4e00}-\\u{9fa5}]{1,16}", 1..8),
        leading_ws in "[ \\t\\r\\n]{0,6}",
        trailing_ws in "[ \\t\\r\\n]{0,6}",
    ) {
        let lf = lines.join("\n");
        let crlf = format!("{leading_ws}{}{trailing_ws}", lines.join("\r\n"));
        let cr = format!("{leading_ws}{}{trailing_ws}", lines.join("\r"));

        let mut ctx = CaptureContext::new(test_device(9));
        let CaptureOutcome::New(c_lf) = prepare(raw_text(&lf, 1_000), &mut ctx) else {
            prop_assert!(false, "expected New for lf");
            unreachable!();
        };
        let CaptureOutcome::New(c_crlf) = prepare(raw_text(&crlf, 1_001), &mut ctx) else {
            prop_assert!(false, "expected New for crlf");
            unreachable!();
        };
        let CaptureOutcome::New(c_cr) = prepare(raw_text(&cr, 1_002), &mut ctx) else {
            prop_assert!(false, "expected New for cr");
            unreachable!();
        };

        prop_assert_eq!(c_lf.content_hash, c_crlf.content_hash);
        prop_assert_eq!(c_lf.content_hash, c_cr.content_hash);
        prop_assert_eq!(
            compute_primary_hash(&[Format::text(crlf)]),
            Some(c_lf.content_hash)
        );
    }

    /// 属性 4：淘汰策略永不淘汰置顶记录、无重复输出，且存活非置顶数量不超过 max_items。
    #[test]
    fn prop_retention_invariants(
        specs in proptest::collection::vec((1u64..100_000u64, any::<bool>()), 0..64),
        max_items in proptest::option::of(0usize..32),
        max_age_ms in proptest::option::of(0u64..50_000u64),
        now_ms in 50_000u64..150_000u64,
    ) {
        let candidates: Vec<RetentionCandidate> = specs
            .into_iter()
            .enumerate()
            .map(|(i, (ms, pinned))| RetentionCandidate {
                id: ClipId::new_v7(ms + i as u64),
                sort_hlc: Hlc::new(ms, (i % 100) as u16).unwrap(),
                pinned,
            })
            .collect();

        let policy = RetentionPolicy { max_items, max_age_ms };
        let evicted = select_evictions(&candidates, &policy, now_ms);
        let evicted_set: HashSet<ClipId> = evicted.iter().copied().collect();

        // 无重复 ID
        prop_assert_eq!(evicted.len(), evicted_set.len());

        // 置顶项绝不被淘汰
        for c in &candidates {
            if c.pinned {
                prop_assert!(!evicted_set.contains(&c.id));
            }
        }

        // 存活非置顶数量受 max_items 约束且未超龄
        let surviving_unpinned: Vec<&RetentionCandidate> = candidates
            .iter()
            .filter(|c| !c.pinned && !evicted_set.contains(&c.id))
            .collect();
        if let Some(limit) = max_items {
            prop_assert!(surviving_unpinned.len() <= limit);
        }
        if let Some(age_limit) = max_age_ms {
            for c in surviving_unpinned {
                prop_assert!(now_ms.saturating_sub(c.sort_hlc.physical_ms()) <= age_limit);
            }
        }
    }
}
