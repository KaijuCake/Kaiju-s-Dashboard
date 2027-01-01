//! Exercises the real Worker loop against deterministic modelled hardware and
//! isolated local files. No display or DDC API is called, including on
//! native Windows CI. The timeout uses the actual production 15-second window.
#![allow(dead_code)]
#[path = "../src/commands.rs"]
mod commands;
#[path = "../src/ddc_controls.rs"]
mod ddc_controls;
#[path = "../src/model.rs"]
mod model;
#[path = "../src/presets.rs"]
mod preset_impl;
#[path = "../src/profiles.rs"]
mod profile_impl;
#[path = "../src/topology_plan.rs"]
mod topology_plan;
#[path = "../src/worker.rs"]
mod worker;

// These tests use the production mailbox and event model, but cannot call
// WinRT. The mock scanner can deliberately stall like a slow device driver.
#[path = "../src/peripherals.rs"]
mod peripherals;
mod batteryhub {
    use crate::peripherals::PeripheralDevice;
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
    };
    pub static SNAPSHOT: Mutex<Option<Vec<PeripheralDevice>>> = Mutex::new(None);
    pub static READS: AtomicUsize = AtomicUsize::new(0);
    pub fn read_default() -> Option<crate::peripherals::PeripheralSnapshot> {
        READS.fetch_add(1, SeqCst);
        SNAPSHOT
            .lock()
            .unwrap()
            .clone()
            .map(crate::peripherals::PeripheralSnapshot::ready)
    }
    pub fn reset() {
        *SNAPSHOT.lock().unwrap() = None;
        READS.store(0, SeqCst);
    }
}
mod logitech_windows {
    use crate::peripherals::PeripheralDevice;
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
    };
    pub static SCANS: AtomicUsize = AtomicUsize::new(0);
    pub static DEVICES: Mutex<Vec<PeripheralDevice>> = Mutex::new(Vec::new());
    pub static ERROR: Mutex<Option<String>> = Mutex::new(None);
    pub static NOTE: Mutex<Option<String>> = Mutex::new(None);
    pub fn reset() {
        SCANS.store(0, SeqCst);
        DEVICES.lock().unwrap().clear();
        *ERROR.lock().unwrap() = None;
        *NOTE.lock().unwrap() = None;
    }
    pub fn scan(
        _: &[PeripheralDevice],
        active: &dyn Fn() -> bool,
    ) -> Result<(Vec<PeripheralDevice>, Option<String>), String> {
        if !active() {
            return Err("Peripheral scan canceled".into());
        }
        SCANS.fetch_add(1, SeqCst);
        if let Some(error) = ERROR.lock().unwrap().clone() {
            Err(error)
        } else {
            Ok((
                DEVICES.lock().unwrap().clone(),
                NOTE.lock().unwrap().clone(),
            ))
        }
    }
}
mod peripheral_windows {
    use crate::peripherals::PeripheralDevice;
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    };
    pub static DEVICES: Mutex<Vec<PeripheralDevice>> = Mutex::new(Vec::new());
    pub static SCANS: AtomicUsize = AtomicUsize::new(0);
    pub static FINISHED: AtomicUsize = AtomicUsize::new(0);
    pub static FAIL: AtomicBool = AtomicBool::new(false);
    pub static FAIL_SCAN: AtomicUsize = AtomicUsize::new(0);
    pub static GATE: Mutex<()> = Mutex::new(());

    pub fn reset() {
        SCANS.store(0, SeqCst);
        FINISHED.store(0, SeqCst);
        FAIL.store(false, SeqCst);
        FAIL_SCAN.store(0, SeqCst);
        DEVICES.lock().unwrap().clear();
    }
    pub fn scan(active: &dyn Fn() -> bool) -> Result<Vec<PeripheralDevice>, String> {
        if !active() {
            return Err("Peripheral scan canceled".into());
        }
        let scan = SCANS.fetch_add(1, SeqCst) + 1;
        let _g = GATE.lock().unwrap();
        let result = if FAIL.load(SeqCst) || FAIL_SCAN.load(SeqCst) == scan {
            Err("mock scan failed".into())
        } else {
            Ok(DEVICES.lock().unwrap().clone())
        };
        FINISHED.fetch_add(1, SeqCst);
        result
    }
}
use std::path::PathBuf;
use std::sync::Mutex;
static FIXTURE: Mutex<Option<PathBuf>> = Mutex::new(None);
fn fixture_file(name: &str) -> PathBuf {
    FIXTURE
        .lock()
        .unwrap()
        .as_ref()
        .expect("fixture active")
        .join(name)
}
mod profiles {
    pub use crate::profile_impl::{HotkeyAction, HotkeyBindings, HotkeyChord, LayoutProfile};
    pub struct ProfileStore(crate::profile_impl::ProfileStore);
    impl ProfileStore {
        pub fn load_default() -> Result<Self, String> {
            crate::profile_impl::ProfileStore::load(crate::fixture_file("layouts.v1")).map(Self)
        }
    }
    impl std::ops::Deref for ProfileStore {
        type Target = crate::profile_impl::ProfileStore;
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }
    impl std::ops::DerefMut for ProfileStore {
        fn deref_mut(&mut self) -> &mut Self::Target {
            &mut self.0
        }
    }
}
mod presets {
    pub use crate::preset_impl::{BatchResult, shift_brightness};
    pub struct PresetStore(crate::preset_impl::PresetStore);
    impl PresetStore {
        pub fn load_default() -> Result<Self, String> {
            crate::preset_impl::PresetStore::load_from(crate::fixture_file("presets.v1")).map(Self)
        }
    }
    impl std::ops::Deref for PresetStore {
        type Target = crate::preset_impl::PresetStore;
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }
    impl std::ops::DerefMut for PresetStore {
        fn deref_mut(&mut self) -> &mut Self::Target {
            &mut self.0
        }
    }
}
mod layout {
    use crate::model::{DisplayPosition, DisplayTile};
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    };
    pub static APPLIED: AtomicUsize = AtomicUsize::new(0);
    pub static SAVED: AtomicUsize = AtomicUsize::new(0);
    pub static SAVE_DEADLINE: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    pub static RESTORED: AtomicUsize = AtomicUsize::new(0);
    pub static READ_MODES: AtomicUsize = AtomicUsize::new(0);
    pub static PREVIEW_MAPS: AtomicUsize = AtomicUsize::new(0);
    pub static APPLY_GATE: Mutex<()> = Mutex::new(());
    pub static TILES: Mutex<Vec<DisplayTile>> = Mutex::new(vec![]);
    pub fn reset() {
        for n in [&APPLIED, &SAVED, &RESTORED, &READ_MODES, &PREVIEW_MAPS] {
            n.store(0, SeqCst);
        }
        *SAVE_DEADLINE.lock().unwrap() = None;
        *TILES.lock().unwrap() = vec![
            DisplayTile {
                device_name: "DISPLAY1".into(),
                route_key: "(0,1,1):(0,1,2):physical-A".into(),
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                primary: true,
            },
            DisplayTile {
                device_name: "DISPLAY2".into(),
                route_key: "(0,1,2):(0,1,3):physical-B".into(),
                x: 1920,
                y: 0,
                width: 1920,
                height: 1080,
                primary: false,
            },
        ];
    }
    pub struct Layout;
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct DisplayMode {
        pub width: u32,
        pub height: u32,
        pub refresh_hz: u32,
        pub rotation: u32,
    }
    #[derive(Clone, Debug)]
    pub struct DisplayModes {
        pub current: DisplayMode,
        pub available: Vec<DisplayMode>,
    }
    pub const CURRENT: DisplayMode = DisplayMode {
        width: 1920,
        height: 1080,
        refresh_hz: 60,
        rotation: 0,
    };
    pub const NEXT: DisplayMode = DisplayMode {
        width: 1080,
        height: 1920,
        refresh_hz: 60,
        rotation: 90,
    };
    impl Layout {
        pub fn save_trial(
            &self,
            deadline: std::time::Instant,
            stopping: &AtomicBool,
        ) -> Result<(), String> {
            if std::time::Instant::now() >= deadline || stopping.load(SeqCst) {
                return Err("Mock confirmation timed out or dashboard closing".into());
            }
            *SAVE_DEADLINE.lock().unwrap() = Some(deadline);
            SAVED.fetch_add(1, SeqCst);
            Ok(())
        }
        pub fn restore(&self) -> Result<(), String> {
            RESTORED.fetch_add(1, SeqCst);
            Ok(())
        }
        pub fn preview_map(&mut self) -> Result<Vec<DisplayTile>, String> {
            PREVIEW_MAPS.fetch_add(1, SeqCst);
            display_map()
        }
    }
    pub fn display_map() -> Result<Vec<DisplayTile>, String> {
        if crate::topology_windows::has_clone() {
            return Err("Mock clone has no extended-desktop map".into());
        }
        Ok(TILES.lock().unwrap().clone())
    }
    fn applied() -> Result<Layout, String> {
        APPLIED.fetch_add(1, SeqCst);
        let _apply_in_flight = APPLY_GATE.lock().unwrap();
        Ok(Layout)
    }
    pub fn swap(_: &str, _: &str) -> Result<Layout, String> {
        applied()
    }
    pub fn swap_expected(expected: &[DisplayTile], _: &str, _: &str) -> Result<Layout, String> {
        if expected != display_map()?.as_slice() {
            return Err("The display arrangement changed since it was loaded.".into());
        }
        applied()
    }
    pub fn arrange(_: &[DisplayTile], _: &[DisplayPosition]) -> Result<Layout, String> {
        applied()
    }
    pub fn arrange_with_primary(
        _: &[DisplayTile],
        _: &[DisplayPosition],
        _: &str,
    ) -> Result<Layout, String> {
        applied()
    }
    pub fn make_primary(_: &[DisplayTile], _: &str) -> Result<Layout, String> {
        applied()
    }
    pub fn display_modes(_: &[DisplayTile], _: &str) -> Result<DisplayModes, String> {
        READ_MODES.fetch_add(1, SeqCst);
        Ok(DisplayModes {
            current: CURRENT,
            available: vec![CURRENT, NEXT],
        })
    }
    pub fn preview_mode(
        _: &[DisplayTile],
        _: &str,
        _: DisplayMode,
        _: DisplayMode,
    ) -> Result<Layout, String> {
        applied()
    }
}
mod monitors {
    use crate::ddc_controls::{Change, Control, Controls, Selection};
    use crate::model::{Monitor, Setting};
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
    };
    pub static SCANS: AtomicUsize = AtomicUsize::new(0);
    pub static WRITES: AtomicUsize = AtomicUsize::new(0);
    pub static DDC_READS: AtomicUsize = AtomicUsize::new(0);
    pub static DDC_WRITES: AtomicUsize = AtomicUsize::new(0);
    pub static WRITE_GATE: Mutex<()> = Mutex::new(());
    pub static DEVICES: Mutex<Vec<Monitor>> = Mutex::new(vec![]);
    pub static LOG: Mutex<Vec<String>> = Mutex::new(vec![]);
    pub fn reset() {
        for n in [&SCANS, &WRITES, &DDC_READS, &DDC_WRITES] {
            n.store(0, SeqCst);
        }
        LOG.lock().unwrap().clear();
        *DEVICES.lock().unwrap() = vec![
            Monitor {
                id: "A".into(),
                device_name: "DISPLAY1".into(),
                name: "A".into(),
                connection: "HDMI".into(),
                primary: true,
                brightness: Some(40),
                volume: Some(30),
                contrast: Some(60),
            },
            Monitor {
                id: "B".into(),
                device_name: "DISPLAY2".into(),
                name: "B".into(),
                connection: "DP".into(),
                primary: false,
                brightness: Some(70),
                volume: None,
                contrast: None,
            },
        ];
    }
    pub fn list() -> Result<Vec<Monitor>, String> {
        SCANS.fetch_add(1, SeqCst);
        LOG.lock().unwrap().push("scan".into());
        Ok(DEVICES.lock().unwrap().clone())
    }
    pub fn list_brightness() -> Result<Vec<Monitor>, String> {
        LOG.lock().unwrap().push("brightness-scan".into());
        Ok(DEVICES
            .lock()
            .unwrap()
            .iter()
            .cloned()
            .map(|mut m| {
                m.volume = None;
                m.contrast = None;
                m
            })
            .collect())
    }
    pub fn set_linked_brightness(id: &str, before: u8, percent: u8) -> Result<u8, String> {
        let current = DEVICES
            .lock()
            .unwrap()
            .iter()
            .find(|m| m.id == id)
            .and_then(|m| m.brightness);
        if current != Some(before) {
            return Err("Mock brightness changed externally".into());
        }
        set(id, Setting::Brightness, percent)
    }
    pub fn set(id: &str, setting: Setting, percent: u8) -> Result<u8, String> {
        WRITES.fetch_add(1, SeqCst);
        let _in_flight = WRITE_GATE.lock().unwrap();
        LOG.lock()
            .unwrap()
            .push(format!("write:{id}:{setting}:{percent}"));
        let mut devices = DEVICES.lock().unwrap();
        if let Some(m) = devices.iter_mut().find(|m| m.id == id) {
            match setting {
                Setting::Brightness => m.brightness = Some(percent),
                Setting::Contrast => m.contrast = Some(percent),
                Setting::Volume => m.volume = Some(percent),
            }
        }
        // Preserve existing original test's generic mock monitor.
        Ok(percent)
    }
    pub fn ddc_controls(_: &str) -> Result<Controls, String> {
        DDC_READS.fetch_add(1, SeqCst);
        Ok(Controls {
            input: Selection {
                current: Some(17),
                choices: vec![],
            },
            color: Selection {
                current: Some(5),
                choices: vec![],
            },
        })
    }
    pub fn ddc_readback(id: &str) -> Result<Monitor, String> {
        LOG.lock().unwrap().push(format!("ddc-readback:{id}"));
        DEVICES
            .lock()
            .unwrap()
            .iter()
            .find(|m| m.id == id)
            .cloned()
            .ok_or_else(|| "Mock monitor disconnected".into())
    }
    pub fn set_ddc(id: &str, control: Control, value: u8) -> Result<Change, String> {
        DDC_WRITES.fetch_add(1, SeqCst);
        LOG.lock().unwrap().push(format!("ddc:{id}:{value}"));
        if control == Control::ColorPreset {
            let mut devices = DEVICES.lock().unwrap();
            if let Some(m) = devices.iter_mut().find(|m| m.id == id) {
                // Simulate a firmware preset changing brightness and locking contrast.
                m.brightness = Some(85);
                m.contrast = None;
            }
        }
        Ok(Change {
            current: if control == Control::InputSource {
                None
            } else {
                Some(value)
            },
            message: "mock sent".into(),
        })
    }
}
mod topology_windows {
    use crate::topology_plan::{RouteId, TopologyAction, TopologyDevice, TopologyInventory};
    use std::{
        collections::BTreeSet,
        sync::{
            Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
        },
        time::Instant,
    };
    pub static INVENTORY: Mutex<TopologyInventory> = Mutex::new(TopologyInventory {
        devices: Vec::new(),
    });
    pub static SCANS: AtomicUsize = AtomicUsize::new(0);
    pub static APPLIED: AtomicUsize = AtomicUsize::new(0);
    pub static VERIFIED: AtomicUsize = AtomicUsize::new(0);
    pub static SAVED: AtomicUsize = AtomicUsize::new(0);
    pub static RESTORED: AtomicUsize = AtomicUsize::new(0);
    pub static SAVE_DEADLINE: Mutex<Option<Instant>> = Mutex::new(None);
    pub static APPLY_GATE: Mutex<()> = Mutex::new(());
    pub static FAIL_VERIFICATION: AtomicBool = AtomicBool::new(false);

    fn route(id: u32) -> RouteId {
        RouteId {
            adapter_high: 0,
            adapter_low: 1,
            id,
        }
    }

    pub fn reset() {
        for count in [&SCANS, &APPLIED, &VERIFIED, &SAVED, &RESTORED] {
            count.store(0, SeqCst);
        }
        FAIL_VERIFICATION.store(false, SeqCst);
        *SAVE_DEADLINE.lock().unwrap() = None;
        *INVENTORY.lock().unwrap() = TopologyInventory {
            devices: vec![
                TopologyDevice {
                    id: "physical-A".into(),
                    name: "Display A".into(),
                    internal: true,
                    target: route(10),
                    active_source: Some(route(1)),
                    possible_sources: vec![route(1), route(2)],
                },
                TopologyDevice {
                    id: "physical-B".into(),
                    name: "Display B".into(),
                    internal: false,
                    target: route(20),
                    active_source: Some(route(2)),
                    possible_sources: vec![route(1), route(2)],
                },
            ],
        };
    }

    pub fn inventory() -> TopologyInventory {
        INVENTORY.lock().unwrap().clone()
    }

    pub fn read_inventory() -> Result<TopologyInventory, String> {
        SCANS.fetch_add(1, SeqCst);
        Ok(inventory())
    }

    pub fn has_clone() -> bool {
        let mut seen = BTreeSet::new();
        inventory()
            .devices
            .iter()
            .filter_map(|device| device.active_source)
            .any(|source| !seen.insert(source))
    }

    pub struct TopologyPreview {
        original: TopologyInventory,
        trial: TopologyInventory,
        verified: AtomicBool,
    }

    pub fn preview(
        expected: &TopologyInventory,
        action: &TopologyAction,
    ) -> Result<TopologyPreview, String> {
        let original = inventory();
        if &original != expected {
            return Err("Mock topology changed; refresh first.".into());
        }
        let plan = crate::topology_plan::plan(&original, action)?;
        let mut trial = original.clone();
        for device in &mut trial.devices {
            device.active_source = plan
                .active
                .iter()
                .find(|(id, _)| id == &device.id)
                .map(|(_, source)| *source);
        }
        APPLIED.fetch_add(1, SeqCst);
        let _in_flight = APPLY_GATE.lock().unwrap();
        *INVENTORY.lock().unwrap() = trial.clone();
        Ok(TopologyPreview {
            original,
            trial,
            verified: AtomicBool::new(false),
        })
    }

    impl TopologyPreview {
        pub fn verified_inventory(&self) -> Result<TopologyInventory, String> {
            VERIFIED.fetch_add(1, SeqCst);
            let observed = inventory();
            if FAIL_VERIFICATION.load(SeqCst) || observed != self.trial {
                return Err("Mock topology verification failed.".into());
            }
            self.verified.store(true, SeqCst);
            Ok(observed)
        }

        pub fn restore(&self) -> Result<(), String> {
            let mut current = INVENTORY.lock().unwrap();
            if *current != self.trial {
                return Err("Mock topology changed independently; cannot restore.".into());
            }
            *current = self.original.clone();
            RESTORED.fetch_add(1, SeqCst);
            Ok(())
        }

        pub fn save_trial(&self, deadline: Instant, stopping: &AtomicBool) -> Result<(), String> {
            if Instant::now() >= deadline || stopping.load(SeqCst) {
                return Err("Mock confirmation timed out or dashboard closing.".into());
            }
            if !self.verified.load(SeqCst) || inventory() != self.trial {
                return Err("Mock topology was not verified or changed.".into());
            }
            *SAVE_DEADLINE.lock().unwrap() = Some(deadline);
            SAVED.fetch_add(1, SeqCst);
            Ok(())
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use commands::{Command, Event};
    use model::Setting;
    use std::{
        sync::{
            MutexGuard,
            atomic::{AtomicUsize, Ordering::SeqCst},
        },
        thread,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };
    use worker::Worker;
    static LOCK: Mutex<()> = Mutex::new(());
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    struct Fixture {
        _lock: MutexGuard<'static, ()>,
        path: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let lock = LOCK.lock().expect("worker tests run serially");
            let path = std::env::temp_dir().join(format!(
                "kaiju-worker-fixture-{}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                NEXT.fetch_add(1, SeqCst)
            ));
            std::fs::create_dir(&path).unwrap();
            *FIXTURE.lock().unwrap() = Some(path.clone());
            layout::reset();
            monitors::reset();
            topology_windows::reset();
            peripheral_windows::reset();
            logitech_windows::reset();
            batteryhub::reset();
            Self { _lock: lock, path }
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            *FIXTURE.lock().unwrap() = None;
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
    fn await_event(w: &Worker, ms: u64, mut predicate: impl FnMut(&Event) -> bool) -> Event {
        let deadline = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < deadline {
            if let Some(e) = w.try_recv() {
                if predicate(&e) {
                    return e;
                }
            }
            thread::sleep(Duration::from_millis(2));
        }
        panic!("worker did not deliver expected event");
    }
    fn start(w: &Worker, command: Command) -> Instant {
        w.submit(command);
        let Event::LayoutPending { deadline } =
            await_event(w, 3000, |x| matches!(x, Event::LayoutPending { .. }))
        else {
            unreachable!("matched layout pending event");
        };
        await_event(w, 3000, |x| matches!(x, Event::DisplayMap(Ok(_))));
        deadline
    }
    fn arrange() -> Command {
        Command::Arrange {
            expected: vec![],
            positions: vec![],
        }
    }
    fn set(w: &Worker, id: &str, percent: u8, request: u64) {
        w.submit(Command::Set {
            id: id.into(),
            setting: Setting::Brightness,
            percent,
            request,
        })
    }
    fn gain(w: &Worker, id: &str, percent: u8, request: u64) {
        w.submit(Command::Set {
            id: id.into(),
            setting: Setting::Volume,
            percent,
            request,
        });
    }

    fn topology(action: topology_plan::TopologyAction) -> Command {
        Command::PreviewTopology {
            expected: topology_windows::inventory(),
            action,
        }
    }

    fn start_topology(w: &Worker, action: topology_plan::TopologyAction) -> Instant {
        w.submit(topology(action));
        let Event::TopologyPending {
            deadline,
            result: Ok(_),
        } = await_event(w, 3000, |e| matches!(e, Event::TopologyPending { .. }))
        else {
            panic!("expected verified topology preview");
        };
        deadline
    }

    #[test]
    fn topology_clone_keeps_only_on_explicit_confirmation_and_blocks_other_mutations() {
        use topology_plan::TopologyAction;
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        w.submit(Command::ReadTopology);
        assert!(
            matches!(await_event(&w, 3000, |e| matches!(e, Event::Topology(_))),
            Event::Topology(Ok(ref inventory)) if inventory == &topology_windows::inventory())
        );
        let deadline = start_topology(
            &w,
            TopologyAction::Duplicate {
                target: "physical-B".into(),
                from: "physical-A".into(),
            },
        );
        assert!(topology_windows::has_clone());
        assert_eq!(topology_windows::APPLIED.load(SeqCst), 1);
        assert_eq!(topology_windows::SAVED.load(SeqCst), 0);

        // A second topology command, ordinary arrangement and explicit read
        // are not allowed to replace/inspect the pending transaction.
        w.submit(topology(TopologyAction::ExtendAll));
        w.submit(arrange());
        w.submit(Command::ReadTopology);
        await_event(&w, 3000, |e| matches!(e, Event::Topology(Err(_))));
        gain(&w, "A", 80, 700);
        await_event(&w, 3000, |e| {
            matches!(
                e,
                Event::SetResult {
                    request: 700,
                    result: Err(_),
                    ..
                }
            )
        });
        assert_eq!(topology_windows::SCANS.load(SeqCst), 1);
        assert_eq!(topology_windows::APPLIED.load(SeqCst), 1);
        assert_eq!(layout::APPLIED.load(SeqCst), 0);
        assert_eq!(monitors::WRITES.load(SeqCst), 0);

        w.submit(Command::KeepLayout);
        await_event(&w, 3000, |e| matches!(e, Event::LayoutFinished(Ok(()))));
        // Clone is valid even when the physical arrangement map can't
        // represent its duplicate source. Never infer failure from that map.
        await_event(&w, 3000, |e| matches!(e, Event::DisplayMap(Err(_))));
        let event = await_event(&w, 3000, |e| matches!(e, Event::Topology(Ok(_))));
        assert!(matches!(event, Event::Topology(Ok(ref inventory))
            if inventory.devices[0].active_source == inventory.devices[1].active_source));
        assert_eq!(topology_windows::SAVED.load(SeqCst), 1);
        assert_eq!(
            *topology_windows::SAVE_DEADLINE.lock().unwrap(),
            Some(deadline)
        );
        assert_eq!(topology_windows::RESTORED.load(SeqCst), 0);
    }

    #[test]
    fn topology_revert_and_quit_restore_without_persisting() {
        use topology_plan::TopologyAction;
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        let original = topology_windows::inventory();
        start_topology(
            &w,
            TopologyAction::Pause {
                target: "physical-B".into(),
            },
        );
        assert!(
            topology_windows::inventory().devices[1]
                .active_source
                .is_none()
        );
        w.submit(Command::Refresh);
        // Deferred refresh cannot run before explicit revert.
        w.submit(Command::ReadDdc { id: "A".into() });
        await_event(&w, 3000, |e| matches!(e, Event::Ddc { result: Err(_), .. }));
        assert_eq!(monitors::SCANS.load(SeqCst), 0);
        assert_eq!(topology_windows::SCANS.load(SeqCst), 0);
        w.submit(Command::RevertLayout);
        await_event(&w, 3000, |e| matches!(e, Event::LayoutFinished(Ok(()))));
        await_event(
            &w,
            3000,
            |e| matches!(e, Event::Topology(Ok(inventory)) if inventory == &original),
        );
        await_event(&w, 3000, |e| matches!(e, Event::Monitors(_)));
        assert_eq!(topology_windows::RESTORED.load(SeqCst), 1);
        start_topology(&w, TopologyAction::ExternalOnly);
        drop(w);
        assert_eq!(topology_windows::RESTORED.load(SeqCst), 2);
        assert_eq!(topology_windows::SAVED.load(SeqCst), 0);
        assert_eq!(topology_windows::inventory(), original);
    }

    #[test]
    fn topology_timeout_restores_and_late_keep_is_ignored() {
        use topology_plan::TopologyAction;
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        let original = topology_windows::inventory();
        let started = Instant::now();
        start_topology(&w, TopologyAction::PcOnly);
        await_event(&w, 18500, |e| {
            matches!(e, Event::LayoutFinished(Err(msg))
            if msg.contains("timed out"))
        });
        assert!(started.elapsed() >= Duration::from_secs(15));
        assert_eq!(topology_windows::RESTORED.load(SeqCst), 1);
        await_event(
            &w,
            3000,
            |e| matches!(e, Event::Topology(Ok(inventory)) if inventory == &original),
        );
        w.submit(Command::KeepLayout);
        w.submit(Command::ReadTopology);
        await_event(
            &w,
            3000,
            |e| matches!(e, Event::Topology(Ok(inventory)) if inventory == &original),
        );
        drop(w);
        assert_eq!(topology_windows::SAVED.load(SeqCst), 0);
    }

    #[test]
    fn topology_verification_failure_cannot_be_kept_even_with_direct_command() {
        use topology_plan::TopologyAction;
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        let original = topology_windows::inventory();
        topology_windows::FAIL_VERIFICATION.store(true, SeqCst);
        w.submit(topology(TopologyAction::PcOnly));
        await_event(&w, 3000, |e| {
            matches!(e, Event::TopologyPending { result: Err(_), .. })
        });
        w.submit(Command::KeepLayout);
        await_event(&w, 3000, |e| matches!(e, Event::LayoutFinished(Err(_))));
        assert_eq!(topology_windows::SAVED.load(SeqCst), 0);
        assert_eq!(topology_windows::RESTORED.load(SeqCst), 1);
        assert_eq!(topology_windows::inventory(), original);
    }

    #[test]
    fn stale_topology_request_is_refused_before_apply_and_ordinary_trial_blocks_topology() {
        use topology_plan::TopologyAction;
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        let stale = topology(TopologyAction::PcOnly);
        topology_windows::INVENTORY.lock().unwrap().devices[1].id = "replacement-device".into();
        w.submit(stale);
        await_event(&w, 3000, |e| matches!(e, Event::LayoutFinished(Err(_))));
        await_event(&w, 3000, |e| matches!(e, Event::Topology(Ok(_))));
        assert_eq!(topology_windows::APPLIED.load(SeqCst), 0);
        start(&w, arrange());
        let scans = topology_windows::SCANS.load(SeqCst);
        w.submit(topology(TopologyAction::PcOnly));
        w.submit(Command::ReadTopology);
        await_event(&w, 3000, |e| matches!(e, Event::Topology(Err(_))));
        assert_eq!(topology_windows::SCANS.load(SeqCst), scans);
        assert_eq!(topology_windows::APPLIED.load(SeqCst), 0);
        w.submit(Command::RevertLayout);
        await_event(&w, 3000, |e| matches!(e, Event::LayoutFinished(Ok(()))));
    }

    #[test]
    fn topology_keep_reverifies_and_refuses_unrelated_external_change() {
        use topology_plan::TopologyAction;
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        start_topology(&w, TopologyAction::PcOnly);
        // Another process/Windows modifies the physical target inventory
        // while the verified preview is on screen.
        topology_windows::INVENTORY.lock().unwrap().devices[1].id = "replacement-device".into();
        let external = topology_windows::inventory();
        w.submit(Command::KeepLayout);
        await_event(&w, 3000, |e| matches!(e, Event::LayoutFinished(Err(_))));
        await_event(
            &w,
            3000,
            |e| matches!(e, Event::Topology(Ok(i)) if i == &external),
        );
        assert_eq!(topology_windows::SAVED.load(SeqCst), 0);
        assert_eq!(topology_windows::RESTORED.load(SeqCst), 0);
        assert_eq!(topology_windows::inventory(), external);
    }

    #[test]
    fn quit_while_topology_api_is_applying_restores_before_verification_query() {
        use topology_plan::TopologyAction;
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        let stopper = w.stopping_signal_for_test();
        let apply_gate = topology_windows::APPLY_GATE.lock().unwrap();
        w.submit(topology(TopologyAction::PcOnly));
        wait_until(|| topology_windows::APPLIED.load(SeqCst) == 1);
        let shutdown = thread::spawn(move || drop(w));
        wait_until(|| stopper.load(SeqCst));
        drop(apply_gate);
        shutdown.join().unwrap();
        assert_eq!(topology_windows::RESTORED.load(SeqCst), 1);
        assert_eq!(topology_windows::SAVED.load(SeqCst), 0);
        assert_eq!(topology_windows::VERIFIED.load(SeqCst), 0);
    }

    #[test]
    fn preview_defers_ddc_scans_rejects_writes_and_keeps_only_explicitly() {
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        w.submit(Command::Refresh);
        await_event(&w, 3000, |x| matches!(x, Event::DisplayMap(Ok(_))));
        await_event(&w, 3000, |x| matches!(x, Event::Monitors(_)));
        let deadline = start(&w, arrange());
        assert_eq!(layout::APPLIED.load(SeqCst), 1);
        assert_eq!(layout::SAVED.load(SeqCst), 0);
        w.submit(Command::Refresh);
        set(&w, "monitor", 84, 42);
        await_event(&w, 3000, |x| {
            matches!(
                x,
                Event::SetResult {
                    request: 42,
                    result: Err(_),
                    ..
                }
            )
        });
        assert_eq!(monitors::SCANS.load(SeqCst), 1);
        assert_eq!(monitors::WRITES.load(SeqCst), 0);
        w.submit(Command::KeepLayout);
        await_event(&w, 3000, |x| matches!(x, Event::LayoutFinished(Ok(()))));
        await_event(&w, 3000, |x| matches!(x, Event::Monitors(_)));
        assert_eq!(layout::SAVED.load(SeqCst), 1);
        assert_eq!(*layout::SAVE_DEADLINE.lock().unwrap(), Some(deadline));
        assert_eq!(layout::RESTORED.load(SeqCst), 0);
        assert_eq!(monitors::SCANS.load(SeqCst), 2);
    }
    #[test]
    fn revert_and_drop_restore_without_persisting() {
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        start(&w, arrange());
        w.submit(Command::RevertLayout);
        await_event(&w, 3000, |x| matches!(x, Event::LayoutFinished(Ok(()))));
        assert_eq!(layout::RESTORED.load(SeqCst), 1);
        assert_eq!(layout::SAVED.load(SeqCst), 0);
        await_event(&w, 3000, |x| matches!(x, Event::DisplayMap(Ok(_))));
        start(&w, arrange());
        drop(w);
        assert_eq!(layout::RESTORED.load(SeqCst), 2);
        assert_eq!(layout::SAVED.load(SeqCst), 0);
    }
    #[test]
    fn timeout_restores_and_late_keep_cannot_persist() {
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        let started = Instant::now();
        start(&w, arrange());
        await_event(
            &w,
            18500,
            |x| matches!(x,Event::LayoutFinished(Err(e)) if e.contains("timed out")),
        );
        assert!(started.elapsed() >= Duration::from_secs(15));
        assert_eq!(layout::RESTORED.load(SeqCst), 1);
        w.submit(Command::KeepLayout);
        thread::sleep(Duration::from_millis(50));
        assert_eq!(layout::SAVED.load(SeqCst), 0);
    }
    #[test]
    fn same_value_aba_and_rapid_slider_writes_coalesce_to_latest_generation() {
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        for (request, percent) in [60, 95, 60, 80, 60].into_iter().enumerate() {
            set(&w, "A", percent, request as u64);
        }
        await_event(&w, 3000, |x| {
            matches!(
                x,
                Event::SetResult {
                    percent: 60,
                    request: 4,
                    result: Ok(60),
                    ..
                }
            )
        });
        assert_eq!(monitors::WRITES.load(SeqCst), 1);
    }
    #[test]
    fn mode_primary_and_restore_commands_use_same_preview_guard() {
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        let tiles = layout::display_map().unwrap();
        w.submit(Command::SaveLayout {
            name: "Desk".into(),
            expected: tiles.clone(),
        });
        await_event(&w, 3000, |x| matches!(x, Event::Notice(Ok(_))));
        await_event(
            &w,
            3000,
            |x| matches!(x,Event::LayoutProfiles(Ok((p,_))) if p.len()==1),
        );
        w.submit(Command::SetHotkey {
            action: profiles::HotkeyAction::Restore(1),
            chord: Some(profiles::HotkeyChord::parse("Ctrl+Shift+F2").unwrap()),
        });
        await_event(&w, 3000, |x| matches!(x, Event::Notice(Ok(_))));
        await_event(
            &w,
            3000,
            |x| matches!(x,Event::LayoutProfiles(Ok((_,b))) if b.get(profiles::HotkeyAction::Restore(1)).unwrap().label()=="Ctrl+Shift+F2"),
        );
        for command in [
            Command::MakePrimary {
                expected: tiles.clone(),
                device_name: "DISPLAY2".into(),
            },
            Command::PreviewMode {
                expected: tiles.clone(),
                device_name: "DISPLAY2".into(),
                original: layout::CURRENT,
                mode: layout::NEXT,
            },
            Command::RestoreLayoutSlot(1),
        ] {
            start(&w, command);
            w.submit(Command::RevertLayout);
            await_event(&w, 3000, |x| matches!(x, Event::LayoutFinished(Ok(()))));
            await_event(&w, 3000, |x| matches!(x, Event::DisplayMap(Ok(_))));
        }
        assert_eq!(layout::APPLIED.load(SeqCst), 3);
        assert_eq!(layout::RESTORED.load(SeqCst), 3);
        assert_eq!(layout::SAVED.load(SeqCst), 0);
    }
    #[test]
    fn already_applied_monitor_gain_same_value_has_distinct_generation_after_reversal() {
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        gain(&w, "A", 42, 1);
        // Let the first monitor speaker-gain write finish without letting the
        // UI consume its event. Windows system endpoint volume is removed.
        wait_until(|| monitors::DEVICES.lock().unwrap()[0].volume == Some(42));
        assert_eq!(monitors::WRITES.load(SeqCst), 1);
        gain(&w, "A", 90, 2);
        gain(&w, "A", 42, 3);
        for request in [1, 3] {
            await_event(&w, 3000, |e| {
                matches!(e,
                    Event::SetResult { setting: Setting::Volume, request: r,
                        percent: 42, result: Ok(42), .. } if *r == request
                )
            });
        }
        assert_eq!(monitors::WRITES.load(SeqCst), 2);
        assert_eq!(monitors::DEVICES.lock().unwrap()[0].volume, Some(42));
    }
    #[test]
    fn preview_blocks_new_hardware_and_preset_commands() {
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        start(&w, arrange());
        w.submit(Command::ReadModes {
            expected: vec![],
            device_name: "DISPLAY1".into(),
        });
        await_event(&w, 3000, |x| {
            matches!(x, Event::Modes { result: Err(_), .. })
        });
        w.submit(Command::ReadDdc { id: "A".into() });
        await_event(&w, 3000, |x| matches!(x, Event::Ddc { result: Err(_), .. }));
        w.submit(Command::SetDdc {
            id: "A".into(),
            control: ddc_controls::Control::InputSource,
            value: 17,
        });
        await_event(&w, 3000, |x| {
            matches!(x, Event::DdcChanged { result: Err(_), .. })
        });
        w.submit(Command::ReadTopology);
        await_event(&w, 3000, |x| matches!(x, Event::Topology(Err(_))));
        gain(&w, "A", 99, 77);
        await_event(&w, 3000, |x| {
            matches!(
                x,
                Event::SetResult {
                    setting: Setting::Volume,
                    request: 77,
                    result: Err(_),
                    ..
                }
            )
        });
        w.submit(Command::SavePreset("Forbidden".into()));
        await_event(&w, 3000, |x| matches!(x, Event::PresetFinished(Err(_))));
        w.submit(Command::ApplyPreset("Forbidden".into()));
        await_event(&w, 3000, |x| matches!(x, Event::PresetFinished(Err(_))));
        assert_eq!(layout::READ_MODES.load(SeqCst), 0);
        assert_eq!(monitors::SCANS.load(SeqCst), 0);
        assert_eq!(monitors::DDC_READS.load(SeqCst), 0);
        assert_eq!(monitors::DDC_WRITES.load(SeqCst), 0);
        assert_eq!(topology_windows::SCANS.load(SeqCst), 0);
        assert_eq!(monitors::WRITES.load(SeqCst), 0);
        assert!(!fixture_file("presets.v1").exists());
        w.submit(Command::RevertLayout);
        await_event(&w, 3000, |x| matches!(x, Event::LayoutFinished(Ok(()))));
    }
    #[test]
    fn stale_swap_cannot_target_reused_display_number() {
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        let expected = layout::display_map().unwrap();
        layout::TILES.lock().unwrap()[1].route_key = "(0,1,2):(0,1,3):different-device".into();
        w.submit(Command::Swap {
            expected,
            first: "DISPLAY1".into(),
            second: "DISPLAY2".into(),
        });
        await_event(&w, 3000, |x| matches!(x, Event::LayoutFinished(Err(_))));
        assert_eq!(layout::APPLIED.load(SeqCst), 0);
    }
    #[test]
    fn input_switch_flushes_pending_writes_and_never_scans_afterwards() {
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        set(&w, "A", 50, 1);
        w.submit(Command::SetDdc {
            id: "A".into(),
            control: ddc_controls::Control::InputSource,
            value: 15,
        });
        await_event(&w, 3000, |x| {
            matches!(
                x,
                Event::DdcChanged {
                    result: Ok(ddc_controls::Change { current: None, .. }),
                    readback: None,
                    ..
                }
            )
        });
        thread::sleep(Duration::from_millis(300));
        assert_eq!(
            *monitors::LOG.lock().unwrap(),
            vec!["write:A:Brightness:50", "ddc:A:15"]
        );
        assert_eq!(monitors::SCANS.load(SeqCst), 0);
        assert_eq!(topology_windows::SCANS.load(SeqCst), 0);
    }
    #[test]
    fn linked_brightness_plans_from_live_levels_after_pending_writes() {
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        // Actual hardware changed outside the dashboard since its cached
        // inventory. One earlier queued individual write must flush first.
        monitors::DEVICES.lock().unwrap()[1].brightness = Some(45);
        set(&w, "A", 90, 1);
        w.submit(Command::ShiftBrightness {
            expected: vec![
                ("a".into(), "display1".into()),
                ("B".into(), "DISPLAY2".into()),
            ],
            delta: 20,
        });
        let event = await_event(&w, 3000, |event| {
            matches!(event, Event::LinkedBrightness(_))
        });
        let Event::LinkedBrightness(Ok((current, batch))) = event else {
            panic!("linked brightness should return fresh hardware reads");
        };
        assert_eq!(
            (current[0].brightness, current[1].brightness),
            (Some(90), Some(45))
        );
        assert_eq!(batch.applied_delta, Some(10));
        assert_eq!(
            batch
                .results
                .iter()
                .map(|r| r.result.clone().unwrap())
                .collect::<Vec<_>>(),
            vec![100, 55]
        );
        assert_eq!(
            *monitors::LOG.lock().unwrap(),
            vec![
                "write:A:Brightness:90",
                "brightness-scan",
                "write:A:Brightness:100",
                "write:B:Brightness:55"
            ]
        );
        assert_eq!(
            monitors::SCANS.load(SeqCst),
            0,
            "must not refresh contrast/volume"
        );
        let writes = monitors::WRITES.load(SeqCst);
        w.submit(Command::ShiftBrightness {
            expected: vec![
                ("A".into(), "DISPLAY1".into()),
                ("B".into(), "DISPLAY2".into()),
            ],
            delta: 10,
        });
        let Event::LinkedBrightness(Ok((_, limited))) = await_event(&w, 3000, |event| {
            matches!(event, Event::LinkedBrightness(_))
        }) else {
            panic!("linked group at upper bound should remain unchanged");
        };
        assert_eq!(limited.applied_delta, Some(0));
        assert_eq!(
            monitors::WRITES.load(SeqCst),
            writes,
            "zero common delta must not poll/write controls repeatedly"
        );
    }

    #[test]
    fn linked_brightness_rejects_new_inventory_and_preview_without_writes() {
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        let expected = vec![
            ("A".into(), "DISPLAY1".into()),
            ("B".into(), "DISPLAY2".into()),
        ];
        monitors::DEVICES.lock().unwrap()[1].device_name = "NEW-DISPLAY".into();
        w.submit(Command::ShiftBrightness {
            expected: expected.clone(),
            delta: -10,
        });
        await_event(&w, 3000, |event| {
            matches!(event, Event::LinkedBrightness(Err(_)))
        });
        assert_eq!(monitors::WRITES.load(SeqCst), 0);
        assert_eq!(*monitors::LOG.lock().unwrap(), vec!["brightness-scan"]);
        start(&w, arrange());
        w.submit(Command::ShiftBrightness {
            expected,
            delta: -10,
        });
        await_event(&w, 3000, |event| {
            matches!(event, Event::LinkedBrightness(Err(_)))
        });
        assert_eq!(monitors::WRITES.load(SeqCst), 0);
        assert_eq!(*monitors::LOG.lock().unwrap(), vec!["brightness-scan"]);
        w.submit(Command::RevertLayout);
        await_event(&w, 3000, |event| {
            matches!(event, Event::LayoutFinished(Ok(())))
        });
    }

    #[test]
    fn color_preset_reads_only_affected_monitor_before_unlocking_controls() {
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        set(&w, "A", 50, 1);
        w.submit(Command::SetDdc {
            id: "A".into(),
            control: ddc_controls::Control::ColorPreset,
            value: 8,
        });
        let changed = await_event(&w, 3000, |event| matches!(event, Event::DdcChanged { .. }));
        let Event::DdcChanged {
            result: Ok(_),
            readback: Some(Ok(monitor)),
            ..
        } = changed
        else {
            panic!("color mode result must include targeted current readback");
        };
        assert_eq!(monitor.id, "A");
        assert_eq!(
            (monitor.brightness, monitor.contrast, monitor.volume),
            (Some(85), None, Some(30))
        );
        assert_eq!(monitors::SCANS.load(SeqCst), 0);
        assert_eq!(
            *monitors::LOG.lock().unwrap(),
            vec!["write:A:Brightness:50", "ddc:A:8", "ddc-readback:A"]
        );
        assert_eq!(monitors::DEVICES.lock().unwrap()[1].brightness, Some(70));
        start(&w, arrange());
        w.submit(Command::SetDdc {
            id: "A".into(),
            control: ddc_controls::Control::ColorPreset,
            value: 5,
        });
        let blocked = await_event(&w, 3000, |event| matches!(event, Event::DdcChanged { .. }));
        assert!(matches!(
            blocked,
            Event::DdcChanged {
                result: Err(_),
                readback: None,
                ..
            }
        ));
        assert_eq!(monitors::DDC_WRITES.load(SeqCst), 1);
        assert_eq!(monitors::SCANS.load(SeqCst), 0);
        w.submit(Command::RevertLayout);
        await_event(&w, 3000, |x| matches!(x, Event::LayoutFinished(Ok(()))));
    }
    #[test]
    fn preset_partial_restore_does_not_write_an_unlisted_replacement() {
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        w.submit(Command::SavePreset("Soft".into()));
        await_event(&w, 3000, |x| matches!(x, Event::PresetFinished(Ok(_))));
        await_event(
            &w,
            3000,
            |x| matches!(x,Event::Presets(Ok(names)) if names==&["Soft"]),
        );
        {
            let mut devices = monitors::DEVICES.lock().unwrap();
            devices[0].brightness = Some(10);
            devices[1].id = "replacement".into();
            devices[1].brightness = Some(15);
        }
        w.submit(Command::ApplyPreset("Soft".into()));
        await_event(
            &w,
            3000,
            |x| matches!(x,Event::PresetFinished(Err(msg)) if msg.contains("skipped")),
        );
        let devices = monitors::DEVICES.lock().unwrap();
        assert_eq!(devices[0].brightness, Some(40));
        assert_eq!(devices[1].brightness, Some(15));
    }
    #[test]
    fn stale_external_settings_are_refused_before_hardware_writes() {
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        w.submit(Command::SavePreset("Desk".into()));
        await_event(&w, 3000, |x| matches!(x, Event::PresetFinished(Ok(_))));
        await_event(
            &w,
            3000,
            |x| matches!(x, Event::Presets(Ok(names)) if names == &["Desk"]),
        );
        let backup = fixture_file("backup.v1");
        let mut external = crate::preset_impl::PresetStore::load_from(&backup).unwrap();
        let mut devices = monitors::list().unwrap();
        devices[0].brightness = Some(85);
        external.capture("Desk", &devices).unwrap();
        assert_eq!(external.revision(), 1);
        let bytes = std::fs::read(&backup).unwrap();
        std::fs::write(fixture_file("presets.v1"), &bytes).unwrap();
        let writes_before = monitors::WRITES.load(SeqCst);
        w.submit(Command::ApplyPreset("Desk".into()));
        await_event(
            &w,
            3000,
            |x| matches!(x, Event::PresetFinished(Err(msg)) if msg.contains("Refresh")),
        );
        assert_eq!(monitors::WRITES.load(SeqCst), writes_before);
        assert_eq!(std::fs::read(fixture_file("presets.v1")).unwrap(), bytes);

        let tiles = layout::display_map().unwrap();
        w.submit(Command::SaveLayout {
            name: "Desk".into(),
            expected: tiles.clone(),
        });
        await_event(&w, 3000, |x| matches!(x, Event::Notice(Ok(_))));
        await_event(
            &w,
            3000,
            |x| matches!(x, Event::LayoutProfiles(Ok((profiles, _))) if profiles.len() == 1),
        );
        let mut external =
            crate::profile_impl::ProfileStore::load(fixture_file("layouts.v1")).unwrap();
        external.remove("Desk").unwrap();
        external.save("Replacement", &tiles).unwrap();
        w.submit(Command::RestoreLayoutSlot(1));
        await_event(
            &w,
            3000,
            |x| matches!(x, Event::LayoutFinished(Err(msg)) if msg.contains("Refresh")),
        );
        assert_eq!(layout::APPLIED.load(SeqCst), 0);
        assert_eq!(external.profiles()[0].name, "Replacement");
    }

    fn wait_until(mut predicate: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(4);
        while !predicate() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(2));
        }
        assert!(predicate(), "worker did not reach synchronization point");
    }

    #[test]
    fn one_worker_wake_per_undrained_burst_and_bounded_continuations_rearm() {
        let _f = Fixture::new();
        let wakes = std::sync::Arc::new(AtomicUsize::new(0));
        let count = wakes.clone();
        let w = Worker::new(move || {
            count.fetch_add(1, SeqCst);
        });

        // Hold the mock scan after the worker has published the topology and map
        // events. This gives deterministic control over the event burst without
        // relying on sleep or calling real driver APIs.
        let scan_guard = monitors::DEVICES.lock().unwrap();
        w.submit(Command::Refresh);
        wait_until(|| monitors::SCANS.load(SeqCst) == 1);
        assert_eq!(wakes.load(SeqCst), 1);

        // A second topology read blocks after incrementing the mock scan count,
        // proving that the first refresh has published all five events.
        let topology_guard = topology_windows::INVENTORY.lock().unwrap();
        w.submit(Command::ReadTopology);
        drop(scan_guard);
        wait_until(|| topology_windows::SCANS.load(SeqCst) == 2);
        assert_eq!(
            wakes.load(SeqCst),
            1,
            "five undrained refresh events should post only one notification"
        );
        let (first, more) = w.take_events(2);
        assert!(more);
        assert!(matches!(
            first.as_slice(),
            [Event::Topology(Ok(_)), Event::DisplayMap(Ok(_))]
        ));
        let (second, more) = w.take_events(2);
        assert!(more);
        assert!(matches!(
            second.as_slice(),
            [Event::Monitors(_), Event::LayoutProfiles(Ok(_))]
        ));
        let (last, more) = w.take_events(2);
        assert!(!more);
        assert!(matches!(last.as_slice(), [Event::Presets(Ok(_))]));

        // Once empty, the producer must wake the consumer again. This catches
        // a latch that remains stuck after the last bounded continuation.
        drop(topology_guard);
        wait_until(|| wakes.load(SeqCst) == 2);
        let (next, more) = w.take_events(16);
        assert!(!more);
        assert!(matches!(next.as_slice(), [Event::Topology(Ok(_))]));
        assert!(w.take_events(16).0.is_empty());
    }

    #[test]
    fn repeated_queued_reads_coalesce_without_crossing_mutating_commands() {
        let _f = Fixture::new();
        let w = Worker::new(|| {});

        // Backlog 300 requests while the mock monitor scan is blocked. The
        // Set between two refresh bursts is a barrier: both reads must happen,
        // with the confirmed hardware write before the second one. The topology
        // reads form their own contiguous burst and are collapsed separately.
        let scan_guard = monitors::DEVICES.lock().unwrap();
        w.submit(Command::Refresh);
        wait_until(|| monitors::SCANS.load(SeqCst) == 1);
        for _ in 0..100 {
            w.submit(Command::Refresh);
        }
        set(&w, "A", 83, 75);
        for _ in 0..100 {
            w.submit(Command::Refresh);
        }
        for _ in 0..100 {
            w.submit(Command::ReadTopology);
        }
        w.submit(Command::ReadDdc { id: "A".into() });
        drop(scan_guard);

        await_event(&w, 4000, |e| matches!(e, Event::Ddc { result: Ok(_), .. }));
        assert_eq!(monitors::SCANS.load(SeqCst), 3);
        assert_eq!(topology_windows::SCANS.load(SeqCst), 4);
        assert_eq!(
            *monitors::LOG.lock().unwrap(),
            ["scan", "scan", "write:A:Brightness:83", "scan"]
        );
        assert_eq!(monitors::WRITES.load(SeqCst), 1);
        assert_eq!(monitors::DEVICES.lock().unwrap()[0].brightness, Some(83));
    }

    #[test]
    fn peripherals_are_demand_driven_and_latest_generation_is_the_only_result() {
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        w.submit(Command::Refresh);
        await_event(&w, 3000, |e| matches!(e, Event::Presets(_)));
        assert_eq!(peripheral_windows::SCANS.load(SeqCst), 0);
        assert_eq!(batteryhub::READS.load(SeqCst), 0);
        let gate = peripheral_windows::GATE.lock().unwrap();
        w.submit(Command::ReadPeripherals { generation: 1 });
        wait_until(|| peripheral_windows::SCANS.load(SeqCst) == 1);
        for generation in 1..=300 {
            w.submit(Command::ReadPeripherals { generation });
        }
        // Repeated same generation does not require a second read.
        for _ in 0..100 {
            w.submit(Command::ReadPeripherals { generation: 300 });
        }
        assert_eq!(peripheral_windows::SCANS.load(SeqCst), 1);
        // A slow peripheral read never postpones rollback or hardware work.
        start(&w, arrange());
        w.submit(Command::RevertLayout);
        await_event(&w, 3000, |e| matches!(e, Event::LayoutFinished(Ok(()))));
        assert_eq!(layout::RESTORED.load(SeqCst), 1);
        drop(gate);
        // The first peripheral event must be the most recent generation,
        // not the initial stalled read or any of the coalesced requests.
        let event = await_event(&w, 3000, |e| matches!(e, Event::Peripherals { .. }));
        assert!(matches!(
            event,
            Event::Peripherals {
                generation: 300,
                result: Ok(_)
            }
        ));
        assert_eq!(peripheral_windows::SCANS.load(SeqCst), 2);
        // Superseded inventory completed, but must not launch Logitech HID++.
        assert_eq!(logitech_windows::SCANS.load(SeqCst), 1);
        w.submit(Command::ReadPeripherals { generation: 300 });
        w.submit(Command::ReadPeripherals { generation: 301 });
        let event = await_event(&w, 3000, |e| matches!(e, Event::Peripherals { .. }));
        assert!(matches!(
            event,
            Event::Peripherals {
                generation: 301,
                result: Ok(_)
            }
        ));
        assert_eq!(peripheral_windows::SCANS.load(SeqCst), 3);
    }

    #[test]
    fn companion_snapshot_is_authoritative_with_empty_and_missing_fallback() {
        use peripherals::{
            BatterySource, ConnectionStatus, DeviceCategory, PeripheralDevice, Transport,
        };
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        let device = PeripheralDevice {
            id: "batteryhub:headset-a".into(),
            container_id: None,
            name: "Fixture headset".into(),
            category: DeviceCategory::Headset,
            transport: Transport::Unknown,
            connection: ConnectionStatus::Connected,
            battery: None,
            voltage_mv: None,
            source: BatterySource::Unknown,
            charging: None,
        };
        *batteryhub::SNAPSHOT.lock().unwrap() = Some(vec![device.clone()]);
        w.submit(Command::ReadPeripherals { generation: 1 });
        let event = await_event(&w, 3000, |e| matches!(e, Event::Peripherals { .. }));
        assert!(matches!(
            event,
            Event::Peripherals { generation: 1, result: Ok(ref snapshot) }
                if snapshot.devices == vec![device.clone()]
        ));
        assert_eq!(
            peripheral_windows::SCANS.load(SeqCst),
            0,
            "fresh companion data must not initiate extra Windows reads"
        );
        assert_eq!(batteryhub::READS.load(SeqCst), 1);
        assert_eq!(
            logitech_windows::SCANS.load(SeqCst),
            0,
            "companion avoids direct hardware queries"
        );
        // None models the companion adapter rejecting stale, unreadable or
        // invalid snapshots. Empty and all-invalid identities also fall back.
        let invalid = PeripheralDevice {
            id: String::new(),
            ..device
        };
        for (generation, companion) in [(2, None), (3, Some(vec![])), (4, Some(vec![invalid]))] {
            *batteryhub::SNAPSHOT.lock().unwrap() = companion;
            w.submit(Command::ReadPeripherals { generation });
            let event = await_event(&w, 3000, |e| matches!(e, Event::Peripherals { .. }));
            assert!(matches!(
                event,
                Event::Peripherals { generation: g, result: Ok(ref snapshot) }
                    if g == generation && snapshot.devices.is_empty()
            ));
        }
        assert_eq!(peripheral_windows::SCANS.load(SeqCst), 3);
        assert_eq!(batteryhub::READS.load(SeqCst), 4);
    }

    #[test]
    fn logitech_fallback_isolated_preserves_windows_and_fresh_exact_identity() {
        use peripherals::{
            BatterySource, ConnectionStatus, DeviceCategory, PeripheralDevice, Transport,
        };
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        let native = PeripheralDevice {
            id: "native-mouse".into(),
            container_id: Some("12345678-1234-1234-1234-123456789abc".into()),
            name: "Fixture mouse".into(),
            category: DeviceCategory::Mouse,
            transport: Transport::Usb,
            connection: ConnectionStatus::Connected,
            battery: Some(12),
            voltage_mv: None,
            source: BatterySource::WindowsDeviceProperty,
            charging: None,
        };
        *peripheral_windows::DEVICES.lock().unwrap() = vec![native.clone()];
        let direct = PeripheralDevice {
            id: "hidpp-mouse".into(),
            battery: Some(76),
            source: BatterySource::LogitechHidpp,
            ..native.clone()
        };
        *logitech_windows::DEVICES.lock().unwrap() = vec![direct];
        w.submit(Command::ReadPeripherals { generation: 1 });
        let event = await_event(&w, 3000, |e| matches!(e, Event::Peripherals { .. }));
        assert!(
            matches!(event, Event::Peripherals { generation:1, result:Ok(ref snapshot) } if snapshot.devices.len()==1 && snapshot.devices[0].battery==Some(76) && snapshot.devices[0].source==BatterySource::LogitechHidpp)
        );
        // A failure of the supplementary reader never erases valid Windows data.
        *logitech_windows::ERROR.lock().unwrap() = Some("mock receiver busy".into());
        w.submit(Command::ReadPeripherals { generation: 2 });
        let event = await_event(&w, 3000, |e| matches!(e, Event::Peripherals { .. }));
        assert!(
            matches!(event, Event::Peripherals { generation:2, result:Ok(ref snapshot) } if snapshot.devices.len()==1 && snapshot.devices[0].battery==Some(12) && snapshot.provider_note.as_deref().is_some_and(|n| n.contains("mock receiver busy")))
        );
        assert_eq!(logitech_windows::SCANS.load(SeqCst), 2);
    }

    #[test]
    fn independent_logitech_failure_note_does_not_hide_successful_device() {
        use peripherals::{
            BatterySource, ConnectionStatus, DeviceCategory, PeripheralDevice, Transport,
        };
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        let keyboard = PeripheralDevice {
            id: "hidpp-keyboard".into(),
            container_id: None,
            name: "Fixture keyboard".into(),
            category: DeviceCategory::Keyboard,
            transport: Transport::Wireless,
            connection: ConnectionStatus::Connected,
            battery: Some(76),
            voltage_mv: None,
            source: BatterySource::LogitechHidpp,
            charging: None,
        };
        *logitech_windows::DEVICES.lock().unwrap() = vec![keyboard.clone()];
        *logitech_windows::NOTE.lock().unwrap() =
            Some("LIGHTSPEED C539 pairing unavailable.".into());
        for (generation, fail_windows) in [(1, false), (2, true)] {
            peripheral_windows::FAIL.store(fail_windows, SeqCst);
            w.submit(Command::ReadPeripherals { generation });
            let event = await_event(&w, 3000, |e| matches!(e, Event::Peripherals { .. }));
            assert!(matches!(
                event,
                Event::Peripherals { generation: g, result: Ok(ref snapshot) }
                    if g == generation && snapshot.devices == vec![keyboard.clone()]
                    && snapshot.provider_note.as_deref().is_some_and(|note| note.contains("LIGHTSPEED C539")
                        && (!fail_windows || note.contains("Windows battery inventory unavailable")))
            ));
        }
    }

    #[test]
    fn cancel_discards_pending_and_active_even_if_generation_reused() {
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        let gate = peripheral_windows::GATE.lock().unwrap();
        w.submit(Command::ReadPeripherals { generation: 1 });
        wait_until(|| peripheral_windows::SCANS.load(SeqCst) == 1);
        w.submit(Command::ReadPeripherals { generation: 2 });
        peripheral_windows::FAIL_SCAN.store(1, SeqCst);
        w.submit(Command::CancelPeripherals);
        // A new request proves canceled queued generation 2 is not replayed.
        // Reuse 1 before releasing the old call to test the scanner's
        // independent serial: the canceled old generation returns an error
        // and only the subsequent successful read should be published.
        w.submit(Command::ReadPeripherals { generation: 1 });
        drop(gate);
        let event = await_event(&w, 3000, |e| matches!(e, Event::Peripherals { .. }));
        assert!(matches!(
            event,
            Event::Peripherals {
                generation: 1,
                result: Ok(_)
            }
        ));
        assert_eq!(peripheral_windows::SCANS.load(SeqCst), 2);
        assert_eq!(peripheral_windows::FINISHED.load(SeqCst), 2);
        // Generation reuse does not authorize the old scan's next provider.
        assert_eq!(logitech_windows::SCANS.load(SeqCst), 1);
        peripheral_windows::FAIL.store(true, SeqCst);
        w.submit(Command::ReadPeripherals { generation: 3 });
        let event = await_event(&w, 3000, |e| matches!(e, Event::Peripherals { .. }));
        assert!(
            matches!(event, Event::Peripherals { generation: 3, result: Err(ref e) } if e == "mock scan failed")
        );
        assert_eq!(peripheral_windows::SCANS.load(SeqCst), 3);
    }

    #[test]
    fn quit_during_pending_write_flush_never_starts_next_write_or_preview() {
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        let stopper = w.stopping_signal_for_test();
        // Freeze an initial topology scan so the real queue is fully ordered
        // before it starts draining the preview's preceding slider writes.
        let topology_gate = topology_windows::INVENTORY.lock().unwrap();
        let write_gate = monitors::WRITE_GATE.lock().unwrap();
        w.submit(Command::ReadTopology);
        wait_until(|| topology_windows::SCANS.load(SeqCst) == 1);
        set(&w, "A", 51, 201);
        set(&w, "B", 52, 202);
        gain(&w, "A", 60, 203);
        w.submit(arrange());
        drop(topology_gate);
        wait_until(|| monitors::WRITES.load(SeqCst) == 1);

        // Quit while the first native write is still in flight. It can
        // finish, but no next hardware request may begin after stop.
        let shutdown = thread::spawn(move || drop(w));
        wait_until(|| stopper.load(SeqCst));
        drop(write_gate);
        shutdown.join().unwrap();
        assert_eq!(monitors::WRITES.load(SeqCst), 1);
        assert_eq!(monitors::DEVICES.lock().unwrap()[0].volume, Some(30));
        assert_eq!(layout::APPLIED.load(SeqCst), 0);
        assert_eq!(layout::SAVED.load(SeqCst), 0);
    }

    #[test]
    fn quit_while_display_api_is_applying_must_restore_before_preview_queries() {
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        let stopper = w.stopping_signal_for_test();
        let apply_gate = layout::APPLY_GATE.lock().unwrap();
        w.submit(arrange());
        wait_until(|| layout::APPLIED.load(SeqCst) == 1);
        let shutdown = thread::spawn(move || drop(w));
        wait_until(|| stopper.load(SeqCst));
        drop(apply_gate);
        shutdown.join().unwrap();
        assert_eq!(layout::APPLIED.load(SeqCst), 1);
        assert_eq!(layout::RESTORED.load(SeqCst), 1);
        assert_eq!(layout::SAVED.load(SeqCst), 0);
        assert_eq!(layout::PREVIEW_MAPS.load(SeqCst), 0);
    }

    #[test]
    fn quit_during_refresh_topology_scan_skips_followup_monitor_query() {
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        let stopper = w.stopping_signal_for_test();
        let topology_gate = topology_windows::INVENTORY.lock().unwrap();
        w.submit(Command::Refresh);
        wait_until(|| topology_windows::SCANS.load(SeqCst) == 1);
        let shutdown = thread::spawn(move || drop(w));
        wait_until(|| stopper.load(SeqCst));
        drop(topology_gate);
        shutdown.join().unwrap();
        assert_eq!(topology_windows::SCANS.load(SeqCst), 1);
        assert_eq!(monitors::SCANS.load(SeqCst), 0);
        assert_eq!(monitors::WRITES.load(SeqCst), 0);
        assert_eq!(layout::APPLIED.load(SeqCst), 0);
    }

    #[test]
    fn quit_mid_preset_does_not_continue_writing_other_settings() {
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        let stopper = w.stopping_signal_for_test();
        w.submit(Command::SavePreset("Desk".into()));
        await_event(&w, 3000, |e| matches!(e, Event::PresetFinished(Ok(_))));
        // At least two settings must need restoration after capturing.
        {
            let mut monitors = monitors::DEVICES.lock().unwrap();
            monitors[0].brightness = Some(55);
            monitors[0].contrast = Some(66);
            monitors[1].brightness = Some(65);
        }
        let write_gate = monitors::WRITE_GATE.lock().unwrap();
        w.submit(Command::ApplyPreset("Desk".into()));
        wait_until(|| monitors::WRITES.load(SeqCst) == 1);
        let shutdown = thread::spawn(move || drop(w));
        wait_until(|| stopper.load(SeqCst));
        drop(write_gate);
        shutdown.join().unwrap();
        assert_eq!(monitors::WRITES.load(SeqCst), 1);
        // Save captured the preset, Apply enumerated once. No post-quit
        // readback scan or second hardware call followed the in-flight write.
        assert_eq!(monitors::SCANS.load(SeqCst), 2);
    }

    #[test]
    fn shutdown_rolls_back_while_peripheral_driver_is_stalled() {
        let _f = Fixture::new();
        let w = Worker::new(|| {});
        let gate = peripheral_windows::GATE.lock().unwrap();
        w.submit(Command::ReadPeripherals { generation: 1 });
        wait_until(|| peripheral_windows::SCANS.load(SeqCst) == 1);
        w.submit(Command::ReadPeripherals { generation: 2 });
        start(&w, arrange());
        // The mock scan is deliberately blocked. Move Worker ownership to a
        // helper and use a timeout so a regression fails rather than hanging.
        let (done, completion) = std::sync::mpsc::channel();
        let shutdown = thread::spawn(move || {
            drop(w);
            done.send(()).unwrap();
        });
        let result = completion.recv_timeout(Duration::from_secs(3));
        drop(gate);
        shutdown.join().unwrap();
        assert!(result.is_ok(), "shutdown waited on the peripheral driver");
        assert_eq!(layout::RESTORED.load(SeqCst), 1);
        wait_until(|| peripheral_windows::FINISHED.load(SeqCst) == 1);
        assert_eq!(peripheral_windows::SCANS.load(SeqCst), 1);
    }

    #[test]
    fn mock_worker_channel_uses_real_event_batch_api_without_hardware() {
        let (w, commands, events) = Worker::test_channel();
        w.submit(Command::ReadTopology);
        assert!(matches!(
            commands.recv_timeout(Duration::from_secs(1)),
            Ok(Command::ReadTopology)
        ));
        w.submit(Command::ReadPeripherals { generation: 7 });
        assert!(matches!(
            commands.recv_timeout(Duration::from_secs(1)),
            Ok(Command::ReadPeripherals { generation: 7 })
        ));
        w.submit(Command::CancelPeripherals);
        assert!(matches!(
            commands.recv_timeout(Duration::from_secs(1)),
            Ok(Command::CancelPeripherals)
        ));
        events.send(Event::Notice(Ok("mock".into()))).unwrap();
        let (batch, more) = w.take_events(16);
        assert!(!more);
        assert!(matches!(batch.as_slice(), [Event::Notice(Ok(message))] if message == "mock"));
    }
}
