#![allow(dead_code)]
#[path = "../src/model.rs"]
mod model;
#[path = "../src/presets.rs"]
mod presets;

use model::{Monitor, Setting};
use presets::{Preset, PresetStore, linked_brightness, shift_brightness};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

fn monitor(id: &str, brightness: Option<u8>, contrast: Option<u8>, volume: Option<u8>) -> Monitor {
    Monitor {
        id: id.into(),
        device_name: "DISPLAY_REUSED".into(),
        name: "Identical names".into(),
        connection: "Display".into(),
        primary: false,
        brightness,
        contrast,
        volume,
    }
}

#[test]
fn shifts_preserve_offsets_and_clamp_together() {
    let monitors = vec![
        monitor("a", Some(20), None, None),
        monitor("b", Some(80), None, None),
        monitor("c", None, None, None),
    ];
    let plan = linked_brightness(&monitors, "A", 95).unwrap();
    assert_eq!(plan.applied_delta, Some(20));
    assert_eq!(
        plan.writes.iter().map(|w| w.percent).collect::<Vec<_>>(),
        vec![40, 100]
    );
    assert_eq!(plan.skipped[0].id, "c");
    let plan = shift_brightness(&monitors, -90).unwrap();
    assert_eq!(plan.applied_delta, Some(-20));
    assert_eq!(
        plan.writes.iter().map(|w| w.percent).collect::<Vec<_>>(),
        vec![0, 60]
    );
}

#[test]
fn no_op_still_supersedes_prior_absolute_writes() {
    let monitors = vec![
        monitor("a", Some(20), None, None),
        monitor("b", Some(80), None, None),
    ];
    let previous = linked_brightness(&monitors, "a", 40).unwrap();
    let restored = linked_brightness(&monitors, "a", 20).unwrap();
    assert_eq!(previous.writes[0].percent, 40);
    assert_eq!(
        restored
            .writes
            .iter()
            .map(|w| w.percent)
            .collect::<Vec<_>>(),
        vec![20, 80]
    );
}

#[test]
fn linked_requires_supported_anchor_and_nonambiguous_identity() {
    assert!(shift_brightness(&[monitor("a", None, None, None)], 10).is_err());
    assert!(linked_brightness(&[monitor("a", None, None, None)], "a", 10).is_err());
    assert!(linked_brightness(&[monitor("a", Some(20), None, None)], "b", 10).is_err());
    assert!(linked_brightness(&[monitor("a", Some(20), None, None)], "a", 101).is_err());
    assert!(
        shift_brightness(
            &[
                monitor("a", Some(20), None, None),
                monitor("A", Some(20), None, None)
            ],
            10
        )
        .is_err()
    );
    assert!(shift_brightness(&[monitor("a", Some(101), None, None)], 10).is_err());
}

#[test]
fn presets_only_write_supported_saved_physical_ids() {
    let saved = Preset::capture(
        " Desk ",
        &[
            monitor("a", Some(20), Some(30), Some(40)),
            monitor("b", Some(80), None, None),
        ],
    )
    .unwrap();
    assert_eq!(saved.name, "Desk");
    let plan = saved
        .plan(&[
            monitor("A", Some(25), None, Some(10)),
            monitor("z", Some(60), Some(55), Some(27)),
        ])
        .unwrap();
    assert_eq!(plan.writes.len(), 2);
    assert_eq!(plan.writes[0].id, "A");
    assert_eq!(plan.writes[0].percent, 20);
    assert_eq!(plan.writes[1].setting, Setting::Volume);
    assert_eq!(plan.writes[1].percent, 40);
    assert_eq!(plan.skipped.len(), 2);
    assert!(
        plan.skipped
            .iter()
            .any(|s| s.id == "a" && s.setting == Setting::Contrast)
    );
    assert!(
        plan.skipped
            .iter()
            .any(|s| s.id == "b" && s.setting == Setting::Brightness)
    );
}

#[test]
fn execute_continues_after_failure_and_reports_rounding() {
    let plan = shift_brightness(
        &[
            monitor("a", Some(10), None, None),
            monitor("b", Some(20), None, None),
            monitor("c", None, None, None),
        ],
        5,
    )
    .unwrap();
    let outcome = plan.execute(|id, _, percent| {
        if id == "a" {
            Err("unplugged".into())
        } else {
            Ok(percent - 1)
        }
    });
    assert!(outcome.is_partial());
    assert_eq!(outcome.successful_count(), 1);
    assert_eq!(outcome.results[0].result, Err("unplugged".into()));
    assert_eq!(outcome.results[1].result, Ok(24));
    assert_eq!(outcome.skipped.len(), 1);
}

struct TestFolder(PathBuf);
static COUNTER: AtomicUsize = AtomicUsize::new(0);
impl TestFolder {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "kaiju-preset-test-{}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    fn path(&self) -> PathBuf {
        self.0.join("settings-presets.v1")
    }
}
impl Drop for TestFolder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn persistence_roundtrip_update_and_remove() {
    let folder = TestFolder::new();
    let path = folder.path();
    let mut store = PresetStore::load_from(&path).unwrap();
    assert_eq!(store.revision(), 0);
    store
        .capture(
            "Evening 夜",
            &[monitor("physical#1", Some(20), None, Some(30))],
        )
        .unwrap();
    let mut loaded = PresetStore::load_from(&path).unwrap();
    assert_eq!(loaded.revision(), 1);
    assert_eq!(loaded.presets, store.presets);
    loaded
        .capture(
            "evening 夜",
            &[monitor("physical#1", Some(40), Some(50), None)],
        )
        .unwrap();
    assert_eq!(loaded.presets.len(), 1);
    assert_eq!(loaded.revision(), 2);
    assert_eq!(
        loaded.find("EVENING 夜").unwrap().monitors[0].brightness,
        Some(40)
    );
    loaded.remove("Evening 夜").unwrap();
    let empty = PresetStore::load_from(&path).unwrap();
    assert_eq!(empty.revision(), 3);
    assert!(empty.presets.is_empty());
}

#[test]
fn stale_store_cannot_replace_newer_commit() {
    let folder = TestFolder::new();
    let path = folder.path();
    let mut first = PresetStore::load_from(&path).unwrap();
    let mut stale = first.clone();
    first
        .capture("Desk", &[monitor("a", Some(20), None, None)])
        .unwrap();
    let before = fs::read(&path).unwrap();
    assert!(
        stale
            .capture("Travel", &[monitor("a", Some(80), None, None)])
            .is_err()
    );
    assert_eq!(stale.revision(), 0);
    assert!(stale.presets.is_empty());
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn malformed_and_unknown_versions_are_refused_without_writing() {
    let folder = TestFolder::new();
    let path = folder.path();
    let mut store = PresetStore::load_from(&path).unwrap();
    store
        .capture("Desk", &[monitor("a", Some(20), None, None)])
        .unwrap();
    let bytes = fs::read(&path).unwrap();
    for n in 0..bytes.len() {
        fs::write(&path, &bytes[..n]).unwrap();
        assert!(
            PresetStore::load_from(&path).is_err(),
            "prefix {n} was accepted"
        );
    }
    let mut bad = bytes.clone();
    bad[0] ^= 1;
    fs::write(&path, &bad).unwrap();
    assert!(PresetStore::load_from(&path).is_err());
    assert!(
        store
            .capture("Another", &[monitor("b", Some(10), None, None)])
            .is_err()
    );
    assert_eq!(fs::read(&path).unwrap(), bad);
    assert_eq!(store.revision(), 1);
}

#[test]
fn invalid_capture_does_not_create_file() {
    let folder = TestFolder::new();
    let path = folder.path();
    let mut store = PresetStore::load_from(&path).unwrap();
    assert!(
        store
            .capture("  ", &[monitor("a", Some(20), None, None)])
            .is_err()
    );
    assert!(
        store
            .capture("Desk", &[monitor("a", None, None, None)])
            .is_err()
    );
    assert!(
        store
            .capture(
                "Desk",
                &[
                    monitor("a", Some(20), None, None),
                    monitor("A", Some(40), None, None)
                ]
            )
            .is_err()
    );
    assert!(!path.exists());
}

#[test]
fn linked_brightness_preserves_every_pair_offset_at_all_bounds() {
    for first in [0_u8, 1, 10, 50, 99, 100] {
        for second in [0_u8, 1, 10, 50, 99, 100] {
            let monitors = [
                monitor("a", Some(first), None, None),
                monitor("b", Some(second), None, None),
            ];
            for delta in -120_i16..=120 {
                let plan = shift_brightness(&monitors, delta).unwrap();
                let actual = plan.applied_delta.unwrap();
                let a = i16::from(plan.writes[0].percent);
                let b = i16::from(plan.writes[1].percent);
                assert_eq!(a - b, i16::from(first) - i16::from(second));
                assert_eq!(a - i16::from(first), actual);
                assert_eq!(b - i16::from(second), actual);
                assert!((0..=100).contains(&a) && (0..=100).contains(&b));
                assert!(actual.abs() <= delta.abs());
            }
        }
    }
}

#[test]
fn lock_contention_does_not_change_disk_or_memory() {
    let folder = TestFolder::new();
    let path = folder.path();
    let mut store = PresetStore::load_from(&path).unwrap();
    store
        .capture("Desk", &[monitor("a", Some(30), None, None)])
        .unwrap();
    let bytes = fs::read(&path).unwrap();
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path.with_extension("v1.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    assert!(
        store
            .capture("Travel", &[monitor("a", Some(80), None, None)])
            .is_err()
    );
    assert_eq!(store.revision(), 1);
    assert_eq!(store.presets.len(), 1);
    assert_eq!(fs::read(&path).unwrap(), bytes);
    drop(lock);
    store
        .capture("Travel", &[monitor("a", Some(80), None, None)])
        .unwrap();
    assert_eq!(store.revision(), 2);
}

#[test]
fn same_revision_valid_replacement_is_not_applied_or_overwritten() {
    let folder = TestFolder::new();
    let other_folder = TestFolder::new();
    let path = folder.path();
    let mut store = PresetStore::load_from(&path).unwrap();
    store
        .capture("Desk", &[monitor("a", Some(20), None, None)])
        .unwrap();
    assert_eq!(
        store.find_current("Desk").unwrap().monitors[0].brightness,
        Some(20)
    );

    // An independent valid revision-one backup contains different settings.
    let backup_path = other_folder.path();
    let mut backup = PresetStore::load_from(&backup_path).unwrap();
    backup
        .capture("Desk", &[monitor("a", Some(90), None, None)])
        .unwrap();
    assert_eq!(backup.revision(), store.revision());
    let replacement = fs::read(&backup_path).unwrap();
    fs::write(&path, &replacement).unwrap();
    assert!(store.find_current("Desk").unwrap_err().contains("Refresh"));
    assert!(
        store
            .capture("Travel", &[monitor("a", Some(50), None, None)])
            .is_err()
    );
    assert!(store.remove("Desk").is_err());
    assert_eq!(store.revision(), 1);
    assert_eq!(store.presets.len(), 1);
    assert_eq!(store.find("Desk").unwrap().monitors[0].brightness, Some(20));
    assert_eq!(fs::read(&path).unwrap(), replacement);
    let reopened = PresetStore::load_from(&path).unwrap();
    assert_eq!(
        reopened.find_current("Desk").unwrap().monitors[0].brightness,
        Some(90)
    );
}

#[test]
fn linked_and_preset_plans_refuse_invalid_current_identity() {
    let saved = Preset::capture("Desk", &[monitor("a", Some(20), None, None)]).unwrap();
    for invalid in ["\u{0000}".into(), "a".repeat(4097)] {
        let current = [monitor(&invalid, Some(40), None, None)];
        assert!(shift_brightness(&current, -10).is_err());
        assert!(saved.plan(&current).is_err());
    }
}

#[test]
fn idempotent_preset_capture_preserves_revision_and_other_open_readers() {
    let folder = TestFolder::new();
    let path = folder.path();
    let monitor = [monitor("a", Some(20), Some(40), None)];
    let mut first = PresetStore::load_from(&path).unwrap();
    first.capture("Desk", &monitor).unwrap();
    let bytes = fs::read(&path).unwrap();
    let mut second = PresetStore::load_from(&path).unwrap();
    first.capture("Desk", &monitor).unwrap();
    assert_eq!(first.revision(), 1);
    assert_eq!(fs::read(&path).unwrap(), bytes);
    second.capture("Other", &monitor).unwrap();
    assert_eq!(second.revision(), 2);
    let changed = fs::read(&path).unwrap();
    assert!(first.capture("Desk", &monitor).is_err());
    assert_eq!(first.revision(), 1);
    assert_eq!(fs::read(&path).unwrap(), changed);
}
