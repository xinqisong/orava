use orava_core::{CaptureContext, CaptureOutcome, DeviceId, Format, Hlc, Kind, RawClip, prepare};
use orava_store::{SearchQuery, Store};
use rusqlite::{Connection, params};

#[tokio::test]
async fn optimized_search_matches_legacy_sqlite_results_and_order() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let dev = DeviceId::from_bytes([7; 32]);
    let mut context = CaptureContext::new(dev);
    let fixtures = [
        (
            "literal %_\\ and uppercase Alpha",
            Some("FiXtUrE.Exe"),
            true,
            false,
            false,
        ),
        (
            "chinese: 吉林测试 𠀀ß æ",
            Some("browser"),
            false,
            false,
            false,
        ),
        (
            "change \0AfterNul should not match",
            Some("before\0AfterNul"),
            true,
            false,
            false,
        ),
        ("Alpha only marked", Some("fixture.exe"), true, true, false),
        ("ALPHA only deleted", Some("fixture.exe"), true, false, true),
        ("quicksilver lower entry", None, false, false, false),
        (
            "ALPHA exact lower query",
            Some("ordinary"),
            false,
            false,
            false,
        ),
        (
            "https://example.invalid/Alpha",
            Some("ordinary"),
            true,
            false,
            false,
        ),
    ];
    for (i, (value, source, pinned, sensitive, deleted)) in fixtures.into_iter().enumerate() {
        let t = 1_000 + 4 * i as u64;
        let CaptureOutcome::New(clip) = prepare(
            RawClip {
                formats: vec![Format::text(value)],
                source_app: source.map(str::to_owned),
                is_sensitive: false,
                captured_at_ms: t,
            },
            &mut context,
        ) else {
            panic!("synthetic clip did not prepare")
        };
        let id = store.insert(clip).await.unwrap().summary.id;
        if pinned {
            store
                .set_pinned(id, true, Hlc::new(t + 1, 0).unwrap(), dev)
                .await
                .unwrap()
        }
        if sensitive {
            store.set_sensitive(id, true).await.unwrap()
        }
        if deleted {
            store
                .tombstone_delete(id, Hlc::new(t + 2, 0).unwrap(), dev)
                .await
                .unwrap()
        }
    }

    let conn = Connection::open(dir.path().join("orava.db")).unwrap();
    let mut legacy=conn.prepare_cached(
        "SELECT c.id
         FROM classified_clips c
         LEFT JOIN clip_meta pm ON pm.clip_id = c.id AND pm.field = 'pinned'
         LEFT JOIN clip_meta dm ON dm.clip_id = c.id AND dm.field = 'deleted'
         WHERE (dm.value IS NULL OR dm.value != X'01')
           AND (?1 IS NULL OR c.kind = ?1)
           AND (?2 = 0 OR pm.value = X'01')
           AND c.sensitive = 0
           AND (c.preview_text LIKE ?3 ESCAPE '\\' OR COALESCE(c.source_app, '') LIKE ?3 ESCAPE '\\')
         ORDER BY c.sort_hlc DESC, c.id DESC
         LIMIT ?4"
    ).unwrap();
    let cases = [
        "ALPHA",
        "alpha",
        "fixture",
        "吉",
        "吉林测试",
        "𠀀",
        "Æ",
        "ß",
        "afterNul",
        "\0AfterNul",
        "%_\\",
        "%",
        "_",
        "\\",
        "absent",
        " https ",
        "QUICKSILVER",
    ];
    for query in cases {
        let escaped = query
            .trim()
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let pattern = format!("%{escaped}%");
        for pinned in [false, true] {
            for kind in [None, Some(Kind::Text), Some(Kind::Link)] {
                for limit in [1, 5, 60] {
                    let expected: Vec<Vec<u8>> = legacy
                        .query_map(
                            params![
                                kind.map(Kind::as_str),
                                i64::from(pinned),
                                pattern,
                                limit as i64
                            ],
                            |row| row.get(0),
                        )
                        .unwrap()
                        .collect::<Result<_, _>>()
                        .unwrap();
                    let result = store
                        .search_for_preview(
                            SearchQuery {
                                query: query.to_owned(),
                                kind,
                                pinned_only: pinned,
                                limit,
                            },
                            true,
                        )
                        .await
                        .unwrap();
                    let actual: Vec<_> = result
                        .into_iter()
                        .map(|item| {
                            assert!(!item.sensitive);
                            item.id.as_bytes().to_vec()
                        })
                        .collect();
                    assert_eq!(
                        actual, expected,
                        "query={query:?}, pinned={pinned}, kind={kind:?}, limit={limit}"
                    );
                }
            }
        }
    }
}
