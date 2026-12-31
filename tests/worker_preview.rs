//! Integration test for the real Worker command loop using deterministic
//! mock DisplayConfig and DDC backends. It never calls Windows APIs or changes
//! real display settings. The timeout case intentionally waits for the actual
//! 15-second production confirmation window.
#![allow(dead_code)]
#[path = "../src/model.rs"]
mod model;
mod layout {
    use crate::model::{DisplayPosition, DisplayTile};
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    pub static APPLIED: AtomicUsize = AtomicUsize::new(0);
    pub static SAVED: AtomicUsize = AtomicUsize::new(0);
    pub static RESTORED: AtomicUsize = AtomicUsize::new(0);
    pub fn reset() {
        APPLIED.store(0, SeqCst);
        SAVED.store(0, SeqCst);
        RESTORED.store(0, SeqCst);
    }
    pub struct Layout;
    impl Layout {
        pub fn save_trial(&self) -> Result<(), String> {
            SAVED.fetch_add(1, SeqCst);
            Ok(())
        }
        pub fn restore(&self) -> Result<(), String> {
            RESTORED.fetch_add(1, SeqCst);
            Ok(())
        }
        pub fn preview_map(&self) -> Result<Vec<DisplayTile>, String> {
            display_map()
        }
    }
    pub fn display_map() -> Result<Vec<DisplayTile>, String> {
        Ok(vec![])
    }
    pub fn swap(_: &str, _: &str) -> Result<Layout, String> {
        APPLIED.fetch_add(1, SeqCst);
        Ok(Layout)
    }
    pub fn arrange(_: &[DisplayTile], _: &[DisplayPosition]) -> Result<Layout, String> {
        APPLIED.fetch_add(1, SeqCst);
        Ok(Layout)
    }
}
mod monitors {
    use crate::model::{Monitor, Setting};
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    pub static SCANS: AtomicUsize = AtomicUsize::new(0);
    pub static WRITES: AtomicUsize = AtomicUsize::new(0);
    pub fn reset() {
        SCANS.store(0, SeqCst);
        WRITES.store(0, SeqCst);
    }
    pub fn list() -> Result<Vec<Monitor>, String> {
        SCANS.fetch_add(1, SeqCst);
        Ok(vec![])
    }
    pub fn set(_: &str, _: Setting, percent: u8) -> Result<u8, String> {
        WRITES.fetch_add(1, SeqCst);
        Ok(percent)
    }
}
#[path = "../src/worker.rs"]
mod worker;
#[cfg(test)]
mod tests {
    use crate::{
        layout,
        model::{Command, Event, Setting},
        monitors,
        worker::Worker,
    };
    use std::{
        sync::{Mutex, atomic::Ordering::SeqCst},
        thread,
        time::{Duration, Instant},
    };
    static TEST_LOCK: Mutex<()> = Mutex::new(());
    fn await_event(w: &Worker, ms: u64, mut predicate: impl FnMut(Event) -> bool) {
        let deadline = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < deadline {
            if w.try_recv().is_some_and(&mut predicate) {
                return;
            }
            thread::sleep(Duration::from_millis(2));
        }
        panic!("worker did not deliver expected event");
    }
    fn start(w: &Worker) {
        w.submit(Command::Arrange {
            expected: vec![],
            positions: vec![],
        });
        await_event(w, 3000, |x| matches!(x, Event::LayoutPending));
        await_event(w, 3000, |x| matches!(x, Event::DisplayMap(Ok(_))));
    }
    #[test]
    fn preview_defers_ddc_scans_rejects_writes_and_keeps_only_explicitly() {
        let _guard = TEST_LOCK.lock().expect("mock fixtures must run serially");
        layout::reset();
        monitors::reset();
        let w = Worker::new(|| {});
        w.submit(Command::Refresh);
        await_event(&w, 3000, |x| matches!(x, Event::DisplayMap(Ok(_))));
        await_event(&w, 3000, |x| matches!(x, Event::Monitors(_)));
        start(&w);
        assert_eq!(layout::APPLIED.load(SeqCst), 1);
        assert_eq!(layout::SAVED.load(SeqCst), 0);
        w.submit(Command::Refresh);
        w.submit(Command::Set {
            id: "monitor".into(),
            setting: Setting::Brightness,
            percent: 84,
        });
        await_event(&w, 3000, |x| {
            matches!(x, Event::SetResult { result: Err(_), .. })
        });
        assert_eq!(monitors::SCANS.load(SeqCst), 1);
        assert_eq!(monitors::WRITES.load(SeqCst), 0);
        w.submit(Command::KeepLayout);
        await_event(&w, 3000, |x| matches!(x, Event::LayoutFinished(Ok(()))));
        await_event(&w, 3000, |x| matches!(x, Event::Monitors(_)));
        assert_eq!(layout::SAVED.load(SeqCst), 1);
        assert_eq!(layout::RESTORED.load(SeqCst), 0);
        assert_eq!(monitors::SCANS.load(SeqCst), 2);
    }
    #[test]
    fn revert_and_drop_restore_without_persisting() {
        let _guard = TEST_LOCK.lock().expect("mock fixtures must run serially");
        layout::reset();
        monitors::reset();
        let w = Worker::new(|| {});
        start(&w);
        w.submit(Command::RevertLayout);
        await_event(&w, 3000, |x| matches!(x, Event::LayoutFinished(Ok(()))));
        assert_eq!(layout::RESTORED.load(SeqCst), 1);
        assert_eq!(layout::SAVED.load(SeqCst), 0);
        // consume layout finished map before starting again
        await_event(&w, 3000, |x| matches!(x, Event::DisplayMap(Ok(_))));
        start(&w);
        drop(w);
        assert_eq!(layout::RESTORED.load(SeqCst), 2);
        assert_eq!(layout::SAVED.load(SeqCst), 0);
    }
    #[test]
    fn timeout_restores_and_late_keep_cannot_persist() {
        let _guard = TEST_LOCK.lock().expect("mock fixtures must run serially");
        layout::reset();
        monitors::reset();
        let w = Worker::new(|| {});
        let started = Instant::now();
        start(&w);
        await_event(
            &w,
            18500,
            |x| matches!(x,Event::LayoutFinished(Err(e)) if e.contains("timed out")),
        );
        assert!(
            started.elapsed() >= Duration::from_secs(15),
            "the trial timed out too early"
        );
        assert_eq!(layout::RESTORED.load(SeqCst), 1);
        w.submit(Command::KeepLayout);
        thread::sleep(Duration::from_millis(50));
        assert_eq!(layout::SAVED.load(SeqCst), 0);
    }
    #[test]
    fn rapid_slider_writes_coalesce_and_apply_latest_value() {
        let _guard = TEST_LOCK.lock().expect("mock fixtures must run serially");
        layout::reset();
        monitors::reset();
        let w = Worker::new(|| {});
        for percent in 60..70 {
            w.submit(Command::Set {
                id: "monitor".into(),
                setting: Setting::Brightness,
                percent,
            });
        }
        await_event(&w, 3000, |x| {
            matches!(
                x,
                Event::SetResult {
                    percent: 69,
                    result: Ok(69),
                    ..
                }
            )
        });
        assert_eq!(monitors::WRITES.load(SeqCst), 1);
    }
}
