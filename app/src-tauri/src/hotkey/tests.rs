use std::cell::RefCell;
use std::collections::HashSet;

use super::*;
use crate::state::SETTINGS_KEY;
use orava_store::Store;

#[derive(Default)]
struct Fake {
    held: RefCell<HashSet<Shortcut>>,
    blocked: Option<Shortcut>,
    cannot_release: Option<Shortcut>,
}

impl Registry for Fake {
    fn register(&self, key: Shortcut) -> Result<(), IpcError> {
        if self.blocked == Some(key) || !self.held.borrow_mut().insert(key) {
            return Err(IpcError::Platform("busy".into()));
        }
        Ok(())
    }

    fn release(&self, key: Shortcut) -> Result<(), IpcError> {
        if self.cannot_release == Some(key) {
            return Err(IpcError::Platform("busy".into()));
        }
        assert!(self.held.borrow_mut().remove(&key));
        Ok(())
    }
}

fn settings(shortcut: &str) -> AppSettings {
    AppSettings {
        shortcut: shortcut.into(),
        ..AppSettings::default()
    }
}

#[test]
fn rejects_incomplete_unmodified_and_reserved_shortcuts() {
    for chord in [
        "",
        "V",
        "Shift+V",
        "Ctrl+Shift",
        "Ctrl++V",
        "Alt+Alt+K",
        "Alt+F4",
        "Ctrl+Alt+Delete",
        "Alt+Tab",
        "Ctrl+Space",
        "Ctrl+F12",
        "Ctrl+V",
        "CommandOrControl+C",
        "CommandOrControl+1",
        "CommandOrControl+P",
        "CommandOrControl+F",
        "Ctrl+V+W",
    ] {
        assert!(parse(chord).is_err(), "{chord}");
    }
    if orava_platform::platform_name() != "macos" {
        assert!(parse("Super+V").is_err());
    }
    for chord in [
        "Ctrl+Alt+V",
        "Ctrl+Shift+V",
        "Alt+F9",
        "Alt+9",
        "Alt+V",
        orava_platform::default_toggle_shortcut(),
    ] {
        assert!(parse(chord).is_ok(), "{chord}");
    }
}

#[tokio::test]
async fn conflicts_and_write_failures_leave_previous_binding_live() {
    let runtime = Runtime::default();
    let old = settings("Alt+V");
    let old_key = parse(&old.shortcut).unwrap();
    let other = parse("Ctrl+Alt+K").unwrap();
    let registry = Fake {
        blocked: Some(parse("Ctrl+Shift+V").unwrap()),
        ..Fake::default()
    };
    registry.register(other).unwrap();
    runtime.start(&registry, &old.shortcut).unwrap();
    for chord in ["Ctrl+Shift+V", "Ctrl+Alt+K", "Ctrl", "Ctrl+P"] {
        let result = runtime
            .save(&registry, &old, &settings(chord), async |_| {
                panic!("must not persist")
            })
            .await;
        assert!(result.is_err());
    }
    let next = settings("Ctrl+Alt+V");
    let candidate = parse(&next.shortcut).unwrap();
    let result = runtime
        .save(&registry, &old, &next, async |_| {
            assert!(registry.held.borrow().contains(&old_key));
            assert!(registry.held.borrow().contains(&candidate));
            assert_eq!(runtime.active(), Some(old_key));
            Err(IpcError::Storage("simulated".into()))
        })
        .await;
    assert!(matches!(result, Err(IpcError::Storage(_))));
    assert_eq!(runtime.active(), Some(old_key));
    assert_eq!(*registry.held.borrow(), HashSet::from([old_key, other]));
}

#[tokio::test]
async fn failed_release_rolls_back_disk_and_removes_only_candidate() {
    let runtime = Runtime::default();
    let old = settings("Alt+V");
    let old_key = parse(&old.shortcut).unwrap();
    let registry = Fake {
        cannot_release: Some(old_key),
        ..Fake::default()
    };
    runtime.start(&registry, &old.shortcut).unwrap();
    let writes = RefCell::new(Vec::new());
    let result = runtime
        .save(&registry, &old, &settings("Ctrl+Alt+V"), async |s| {
            writes.borrow_mut().push(s.shortcut.clone());
            Ok(())
        })
        .await;
    assert!(result.is_err());
    assert_eq!(writes.into_inner(), ["Ctrl+Alt+V", "Alt+V"]);
    assert_eq!(runtime.active(), Some(old_key));
    assert_eq!(*registry.held.borrow(), HashSet::from([old_key]));
}

#[tokio::test]
async fn reopens_real_temporary_store_then_restores_default() {
    let dir = tempfile::tempdir().unwrap();
    let mut prev = AppSettings {
        language: "en".into(),
        ..AppSettings::default()
    };
    for chord in ["Ctrl+Alt+V", orava_platform::default_toggle_shortcut()] {
        let next = AppSettings {
            shortcut: chord.into(),
            ..prev.clone()
        };
        {
            let store = Store::open(dir.path()).unwrap();
            let runtime = Runtime::default();
            let registry = Fake::default();
            runtime.start(&registry, &prev.shortcut).unwrap();
            runtime
                .save(&registry, &prev, &next, |s| persist(&store, s))
                .await
                .unwrap();
            assert_eq!(
                *registry.held.borrow(),
                HashSet::from([parse(chord).unwrap()])
            );
        }
        let store = Store::open(dir.path()).unwrap();
        let json = store.get_setting(SETTINGS_KEY).await.unwrap().unwrap();
        prev = serde_json::from_str(&json).unwrap();
        assert_eq!(prev, next);
        let restart = Runtime::default();
        restart.start(&Fake::default(), &prev.shortcut).unwrap();
        assert_eq!(restart.active(), Some(parse(chord).unwrap()));
    }
}

#[tokio::test]
async fn startup_conflict_can_be_retried_and_aliases_are_not_registered_twice() {
    let runtime = Runtime::default();
    let old = settings("Alt+V");
    let registry = Fake {
        blocked: Some(parse(&old.shortcut).unwrap()),
        ..Fake::default()
    };
    assert!(runtime.start(&registry, &old.shortcut).is_err());
    assert!(runtime.active().is_none());
    let registry = Fake::default();
    runtime
        .save(&registry, &old, &old, async |_| Ok(()))
        .await
        .unwrap();
    runtime
        .save(&registry, &old, &settings("alt+KeyV"), async |_| Ok(()))
        .await
        .unwrap();
    assert_eq!(
        *registry.held.borrow(),
        HashSet::from([parse("Alt+V").unwrap()])
    );
}

#[test]
fn recording_has_a_bounded_lifetime_and_cancel_is_immediate() {
    let runtime = Runtime::default();
    let now = Instant::now();
    assert!(!runtime.recording(now));
    runtime.set_recording(true);
    assert!(runtime.recording(Instant::now()));
    assert!(!runtime.recording(now + Duration::from_secs(40)));
    runtime.set_recording(false);
    assert!(!runtime.recording(Instant::now()));
}

#[cfg(windows)]
#[tokio::test]
async fn screenshot_chord_is_optional_disjoint_and_keeps_old_binding_on_conflict() {
    let runtime = Runtime::default();
    let registry = Fake {
        blocked: Some(parse("Ctrl+Alt+H").unwrap()),
        ..Fake::default()
    };
    let old = settings("Alt+V");
    runtime.start(&registry, &old.shortcut).unwrap();
    for invalid in ["Alt+V", "Ctrl+Alt+H"] {
        let next = AppSettings {
            screenshot_shortcut: Some(invalid.to_owned()),
            ..old.clone()
        };
        assert!(
            runtime
                .save(&registry, &old, &next, async |_| panic!("must not persist"))
                .await
                .is_err()
        );
    }
    let next = AppSettings {
        screenshot_shortcut: Some("Ctrl+Alt+S".to_owned()),
        ..old.clone()
    };
    let shot = parse("Ctrl+Alt+S").unwrap();
    let panel = parse("Alt+V").unwrap();
    runtime
        .save(&registry, &old, &next, async |_| Ok(()))
        .await
        .unwrap();
    assert_eq!(runtime.bindings().target(shot), Some("screenshot"));
    assert_eq!(runtime.bindings().target(panel), Some("panel"));
    runtime
        .save(&registry, &next, &old, async |_| Ok(()))
        .await
        .unwrap();
    assert_eq!(*registry.held.borrow(), HashSet::from([panel]));
    assert_eq!(runtime.bindings().target(shot), None);
}
