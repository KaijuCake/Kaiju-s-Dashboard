use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::audio::AudioController;
use crate::commands::{Command, Event};
use crate::layout::{self, Layout};
use crate::model::Setting;
use crate::monitors;
use crate::presets::PresetStore;
use crate::profiles::ProfileStore;

// Sliders update optimistically in the UI, while the worker coalesces a burst
// into one hardware write. Bound the delay even during a long continuous
// drag, since DDC/CI devices may react slowly to repeated commands.
const WRITE_DELAY: Duration = Duration::from_millis(90);
const WRITE_MAX_LATENCY: Duration = Duration::from_millis(250);
const LAYOUT_CONFIRMATION: Duration = Duration::from_secs(15);
// Bound contiguous read coalescing so a continuous producer cannot postpone
// the loop's deadline/stop checks indefinitely.
const MAX_COALESCED_READS: usize = 256;

pub struct Worker {
    commands: Option<Sender<Command>>,
    events: Receiver<Event>,
    thread: Option<JoinHandle<()>>,
    peripheral_scanner: Option<PeripheralScanner>,
    stopping: Arc<AtomicBool>,
    wake_pending: Arc<AtomicBool>,
}

impl Worker {
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        let (commands, queue) = mpsc::channel();
        let (outbox, events) = mpsc::channel();
        let stopping = Arc::new(AtomicBool::new(false));
        let wake_pending = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&stopping);
        let pending = Arc::clone(&wake_pending);
        let publish = Arc::new(move |event| {
            // Both independent producers share the same event wake latch.
            // Publish first, then post one notification per undrained burst.
            if outbox.send(event).is_ok() && !pending.swap(true, Ordering::AcqRel) {
                wake();
            }
        });
        let peripheral_scanner = PeripheralScanner::new(Arc::clone(&publish));
        let thread = thread::spawn(move || {
            run(queue, &stop, |event| publish(event));
        });
        Self {
            commands: Some(commands),
            events,
            thread: Some(thread),
            peripheral_scanner: Some(peripheral_scanner),
            stopping,
            wake_pending,
        }
    }

    /// Construct the same command/event channels without starting hardware I/O.
    /// Tests own both ends and explicitly decide when to deliver worker events.
    #[cfg(test)]
    pub(crate) fn test_channel() -> (Self, Receiver<Command>, Sender<Event>) {
        let (commands, queue) = mpsc::channel();
        let (outbox, events) = mpsc::channel();
        (
            Self {
                commands: Some(commands),
                events,
                thread: None,
                peripheral_scanner: None,
                stopping: Arc::new(AtomicBool::new(false)),
                wake_pending: Arc::new(AtomicBool::new(false)),
            },
            queue,
            outbox,
        )
    }

    #[cfg(test)]
    pub(crate) fn stopping_signal_for_test(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stopping)
    }

    pub fn submit(&self, command: Command) {
        // Peripheral enumeration is read-only and may stall inside an OS
        // driver. It never shares the timed rollback/display/audio queue.
        // The mock channel intentionally bypasses this routing.
        if let Some(scanner) = &self.peripheral_scanner {
            match command {
                Command::ReadPeripherals { generation } => {
                    scanner.request(generation);
                    return;
                }
                Command::CancelPeripherals => {
                    scanner.cancel();
                    return;
                }
                _ => {}
            }
        }
        if let Some(commands) = &self.commands {
            let _ = commands.send(command);
        }
    }

    /// Consumer-side disarm/recheck protocol. A producer may have enqueued
    /// while the latch was true and therefore not posted another message. Clear
    /// the latch before the second receive so that such an event is either
    /// retrieved here or a later producer posts a new wake.
    pub fn try_recv(&self) -> Option<Event> {
        if let Ok(event) = self.events.try_recv() {
            return Some(event);
        }
        self.wake_pending.store(false, Ordering::Release);
        let event = self.events.try_recv().ok();
        if event.is_some() {
            self.wake_pending.store(true, Ordering::Release);
        }
        event
    }

    /// Drain a bounded UI batch, preserving event order. If the batch fills,
    /// the caller must post one continuation after processing it. That
    /// continuation may find an empty queue at an exact batch boundary, which
    /// is harmless; it disarms the wake latch. A short batch is known to be
    /// empty at the second receive, so future events post their own wake.
    pub fn take_events(&self, max: usize) -> (Vec<Event>, bool) {
        let max = max.max(1);
        let mut events = Vec::with_capacity(max.min(64));
        while events.len() < max {
            match self.try_recv() {
                Some(event) => events.push(event),
                None => return (events, false),
            }
        }
        (events, true)
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        // Stop accepting/publishing peripheral work before waiting for the
        // main worker's safety-critical rollback. A stuck WinRT enumeration
        // must not prevent restoring the display or shutting down the app.
        self.peripheral_scanner.take();
        self.commands.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

// Prefer a fresh, validated companion export as one authoritative snapshot.
// Do not merge companion and Windows identities or attempt a connection.
// Missing, stale, malformed and empty exports return None or normalize to
// empty, and therefore fall back to the existing local Windows enumeration.
fn read_peripheral_snapshot(
    active: &dyn Fn() -> bool,
) -> Result<crate::peripherals::PeripheralSnapshot, String> {
    use crate::peripherals::PeripheralSnapshot;
    if !active() {
        return Err("Peripheral scan canceled".into());
    }
    if let Some(snapshot) =
        crate::batteryhub::read_default().filter(|snapshot| !snapshot.devices.is_empty())
    {
        return Ok(snapshot);
    }
    // The Windows property inventory remains useful even when a Logitech
    // receiver does not expose a battery percentage. The supplementary
    // provider can query only validated HID++ battery getters on its own
    // eligible collections; never poll those while the companion owns the
    // snapshot. Container identities, not names, determine deduplication.
    let native = crate::peripheral_windows::scan(active);
    if !active() {
        return Err("Peripheral scan canceled".into());
    }
    let direct = crate::logitech_windows::scan(native.as_deref().unwrap_or(&[]), active);
    match (native, direct) {
        (Ok(mut windows), Ok((logitech, note))) => {
            windows.extend(logitech);
            let snapshot = PeripheralSnapshot::ready(windows);
            Ok(match note {
                Some(note) => snapshot.with_provider_note(note),
                None => snapshot,
            })
        }
        (Ok(windows), Err(error)) => Ok(PeripheralSnapshot::ready(windows)
            .with_provider_note(format!("Logitech battery query unavailable: {error}"))),
        (Err(error), Ok((logitech, note))) if !logitech.is_empty() => {
            let note = match note {
                Some(note) => format!("{note} Windows battery inventory unavailable: {error}"),
                None => format!("Windows battery inventory unavailable: {error}"),
            };
            Ok(PeripheralSnapshot::ready(logitech).with_provider_note(note))
        }
        (Err(error), Ok(_)) => Err(error),
        (Err(windows), Err(logitech)) => Err(format!(
            "{windows}; Logitech battery query unavailable: {logitech}"
        )),
    }
}

#[cfg(test)]
#[test]
fn canceled_peripheral_scan_starts_no_provider_work() {
    let canceled = || false;
    assert_eq!(
        read_peripheral_snapshot(&canceled).unwrap_err(),
        "Peripheral scan canceled"
    );
    assert_eq!(
        crate::peripheral_windows::scan(&canceled).unwrap_err(),
        "Peripheral scan canceled"
    );
    assert_eq!(
        crate::logitech_windows::scan(&[], &canceled).unwrap_err(),
        "Peripheral scan canceled"
    );
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ScanRequest {
    generation: u64,
    serial: u64,
}

#[derive(Default)]
struct PeripheralInbox {
    pending: Option<ScanRequest>,
    latest: Option<ScanRequest>,
    serial: u64,
    stopped: bool,
}

// One worker thread, at most one active scan plus one pending latest request.
// No polling loop or timers: the UI explicitly requests every scan. A
// cancellation is immediate for queued work and cooperative within providers;
// a submitted platform call may finish later, but its result is discarded.
// The serial invalidates a
// canceled request even if a caller accidentally reuses its generation.
struct PeripheralScanner {
    inbox: Arc<(Mutex<PeripheralInbox>, Condvar)>,
}

impl PeripheralScanner {
    fn new(publish: Arc<impl Fn(Event) + Send + Sync + 'static>) -> Self {
        let inbox = Arc::new((Mutex::new(PeripheralInbox::default()), Condvar::new()));
        let worker_inbox = Arc::clone(&inbox);
        // The scanner can be idle forever without touching peripherals. No
        // JoinHandle is kept: stop/drop must not wait for a device driver.
        thread::spawn(move || {
            let (lock, available) = &*worker_inbox;
            loop {
                let request = {
                    let state = lock.lock().expect("peripheral inbox");
                    let mut state = available
                        .wait_while(state, |state| !state.stopped && state.pending.is_none())
                        .expect("peripheral inbox");
                    if state.stopped {
                        return;
                    }
                    state.pending.take().expect("requested")
                };
                // Scanner work happens outside lock and on this dedicated
                // thread. It may initialize its own WinRT apartment.
                let active = || {
                    let state = lock.lock().expect("peripheral inbox");
                    !state.stopped && state.latest == Some(request)
                };
                let result = read_peripheral_snapshot(&active);
                let state = lock.lock().expect("peripheral inbox");
                if state.stopped {
                    return;
                }
                if state.latest == Some(request) {
                    // Serialize the publication boundary with cancel/request.
                    // An already enqueued result predating a cancellation
                    // is still generation-tagged; UI must reject stale events.
                    publish(Event::Peripherals {
                        generation: request.generation,
                        result,
                    });
                }
            }
        });
        Self { inbox }
    }

    fn request(&self, generation: u64) {
        let (lock, available) = &*self.inbox;
        let mut state = lock.lock().expect("peripheral inbox");
        if state.stopped || state.latest.is_some_and(|r| r.generation == generation) {
            return;
        }
        state.serial = state.serial.wrapping_add(1);
        let request = ScanRequest {
            generation,
            serial: state.serial,
        };
        state.latest = Some(request);
        state.pending = Some(request);
        available.notify_one();
    }

    fn cancel(&self) {
        let (lock, _) = &*self.inbox;
        let mut state = lock.lock().expect("peripheral inbox");
        state.latest = None;
        state.pending = None;
    }
}

impl Drop for PeripheralScanner {
    fn drop(&mut self) {
        let (lock, available) = &*self.inbox;
        let mut state = lock.lock().expect("peripheral inbox");
        state.stopped = true;
        state.pending = None;
        state.latest = None;
        available.notify_one();
    }
}

struct PendingWrite {
    id: String,
    setting: Setting,
    percent: u8,
    request: u64,
    first_queued: Instant,
    deadline: Instant,
}

fn apply_write(write: PendingWrite, publish: &impl Fn(Event)) {
    let PendingWrite {
        id,
        setting,
        percent,
        request,
        ..
    } = write;
    let result = monitors::set(&id, setting, percent);
    publish(Event::SetResult {
        id,
        setting,
        percent,
        request,
        result,
    });
}

fn publish_map(publish: &impl Fn(Event)) {
    publish(Event::DisplayMap(layout::display_map()));
}

fn publish_finished(result: Result<(), String>, stopping: &AtomicBool, publish: &impl Fn(Event)) {
    publish(Event::LayoutFinished(result));
    // Rollback is mandatory even on shutdown; a fresh map for the UI is not.
    if !stopping.load(Ordering::Acquire) {
        publish_map(publish);
    }
}

fn publish_refresh(stopping: &AtomicBool, publish: &impl Fn(Event)) {
    if stopping.load(Ordering::Acquire) {
        return;
    }
    publish_map(publish);
    if !stopping.load(Ordering::Acquire) {
        publish(match monitors::list() {
            Ok(monitors) => Event::Monitors(monitors),
            Err(error) => Event::Error(error),
        });
    }
}

// A synchronous driver call already in flight cannot always be canceled,
// but Quit must not start the remaining queued writes or follow-up work.
// Dropping the drain also discards all not-yet-started requests on stop.
fn flush_pending<T>(pending: &mut Vec<T>, stopping: &AtomicBool, mut apply: impl FnMut(T)) -> bool {
    for item in pending.drain(..) {
        if stopping.load(Ordering::Acquire) {
            return false;
        }
        apply(item);
    }
    !stopping.load(Ordering::Acquire)
}

fn timeout(saved: &Layout) -> Result<(), String> {
    saved.restore().and(Err(
        "Previous arrangement restored. The confirmation timed out.".into(),
    ))
}

struct PendingAudio {
    id: String,
    percent: u8,
    request: u64,
    first_queued: Instant,
    deadline: Instant,
}
fn with_audio_controller<T>(
    controller: &mut Option<AudioController>,
    operate: impl FnOnce(&AudioController) -> Result<T, String>,
) -> Result<T, String> {
    if controller.is_none() {
        *controller = Some(AudioController::new()?);
    }
    let result = operate(controller.as_ref().expect("initialized"));
    if result.is_err() {
        // An unplugged endpoint or restarted audio service can invalidate
        // the cached COM enumerator. Reopen it for the next explicit request.
        // Never retry a mutation: it may have succeeded before readback failed.
        *controller = None;
    }
    result
}
fn profile_store(store: &mut Option<ProfileStore>) -> Result<&mut ProfileStore, String> {
    if store.is_none() {
        *store = Some(ProfileStore::load_default()?);
    }
    Ok(store.as_mut().expect("initialized"))
}
fn publish_profiles(store: &mut Option<ProfileStore>, publish: &impl Fn(Event)) {
    publish(Event::LayoutProfiles(
        profile_store(store).map(|s| (s.profiles().to_vec(), s.bindings().clone())),
    ));
}
fn preset_store(store: &mut Option<PresetStore>) -> Result<&mut PresetStore, String> {
    if store.is_none() {
        *store = Some(PresetStore::load_default()?);
    }
    Ok(store.as_mut().expect("initialized"))
}
fn publish_presets(store: &mut Option<PresetStore>, publish: &impl Fn(Event)) {
    publish(Event::Presets(
        preset_store(store).map(|s| s.presets.iter().map(|p| p.name.clone()).collect()),
    ));
}
fn read_audio(
    controller: &mut Option<AudioController>,
) -> Result<Vec<crate::audio::AudioEndpoint>, String> {
    with_audio_controller(controller, AudioController::enumerate)
}
fn audio_write(
    write: PendingAudio,
    controller: &mut Option<AudioController>,
    stopping: &AtomicBool,
    publish: &impl Fn(Event),
) {
    let result = with_audio_controller(controller, |a| {
        a.set_volume(&write.id, write.percent, stopping)
    });
    publish(Event::AudioVolume {
        id: write.id,
        percent: write.percent,
        request: write.request,
        result,
    });
}
/// Only equivalent adjacent reads can share a result. Never move a read
/// past a mutation, preview/confirmation, explicit input switch, or another
/// different command. When a scan stalls on a driver, this caps the subsequent
/// re-scans rather than replaying every duplicate queued behind it.
#[derive(Clone, Copy, Eq, PartialEq)]
enum CoalescedRead {
    Refresh,
    Audio,
}

fn coalesced_read(command: &Command) -> Option<CoalescedRead> {
    match command {
        Command::Refresh => Some(CoalescedRead::Refresh),
        Command::ReadAudio => Some(CoalescedRead::Audio),
        _ => None,
    }
}

fn coalesce_adjacent_reads(
    command: &Command,
    commands: &Receiver<Command>,
    lookahead: &mut Option<Command>,
) {
    let Some(read) = coalesced_read(command) else {
        return;
    };
    // The current command has already been popped, including from lookahead.
    // Preserve the first non-equivalent command for the next loop iteration.
    for _ in 0..MAX_COALESCED_READS {
        match commands.try_recv() {
            Ok(next) if coalesced_read(&next) == Some(read) => {}
            Ok(next) => {
                *lookahead = Some(next);
                break;
            }
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
        }
    }
}

fn run(commands: Receiver<Command>, stopping: &AtomicBool, publish: impl Fn(Event)) {
    let mut audio = None;
    let mut profiles = None;
    let mut presets = None;
    let mut audio_writes: Vec<PendingAudio> = Vec::new();
    let mut writes: Vec<PendingWrite> = Vec::new();
    let mut trial: Option<(Layout, Instant)> = None;
    let mut deferred_refresh = false;
    let mut lookahead: Option<Command> = None;
    loop {
        if stopping.load(Ordering::Acquire) {
            if let Some((saved, _)) = trial.take() {
                let _ = saved.restore();
            }
            break;
        }
        let now = Instant::now();
        if trial.as_ref().is_some_and(|(_, deadline)| *deadline <= now) {
            let (saved, _) = trial.take().expect("trial is pending");
            publish_finished(timeout(&saved), stopping, &publish);
            continue;
        }
        if deferred_refresh && trial.is_none() {
            deferred_refresh = false;
            if !flush_pending(&mut writes, stopping, |write| apply_write(write, &publish))
                || !flush_pending(&mut audio_writes, stopping, |write| {
                    audio_write(write, &mut audio, stopping, &publish)
                })
            {
                continue;
            }
            publish(Event::AudioFromRefresh(read_audio(&mut audio)));
            if stopping.load(Ordering::Acquire) {
                continue;
            }
            publish_refresh(stopping, &publish);
            if stopping.load(Ordering::Acquire) {
                continue;
            }
            profiles = None;
            presets = None;
            publish_profiles(&mut profiles, &publish);
            if !stopping.load(Ordering::Acquire) {
                publish_presets(&mut presets, &publish);
            }
            continue;
        }
        if let Some(index) = audio_writes.iter().position(|write| write.deadline <= now) {
            audio_write(audio_writes.remove(index), &mut audio, stopping, &publish);
            continue;
        }
        if let Some(index) = writes.iter().position(|write| write.deadline <= now) {
            apply_write(writes.remove(index), &publish);
            continue;
        }

        let next_deadline = writes
            .iter()
            .map(|write| write.deadline)
            .chain(audio_writes.iter().map(|write| write.deadline))
            .chain(trial.iter().map(|(_, deadline)| *deadline))
            .min();
        let command = if let Some(next) = lookahead.take() {
            Ok(next)
        } else if let Some(deadline) = next_deadline {
            commands.recv_timeout(deadline.saturating_duration_since(now))
        } else {
            commands.recv().map_err(|_| RecvTimeoutError::Disconnected)
        };
        if let Ok(ref command) = command {
            coalesce_adjacent_reads(command, &commands, &mut lookahead);
        }

        if stopping.load(Ordering::Acquire) {
            if let Some((saved, _)) = trial.take() {
                let _ = saved.restore();
            }
            break;
        }
        match command {
            Ok(Command::Refresh) => {
                if trial.is_some() {
                    // Never let a slow monitor capability/DDC scan consume
                    // the confirmation window or delay its rollback.
                    deferred_refresh = true;
                    continue;
                }
                if !flush_pending(&mut writes, stopping, |write| apply_write(write, &publish))
                    || !flush_pending(&mut audio_writes, stopping, |write| {
                        audio_write(write, &mut audio, stopping, &publish)
                    })
                {
                    continue;
                }
                publish(Event::AudioFromRefresh(read_audio(&mut audio)));
                if stopping.load(Ordering::Acquire) {
                    continue;
                }
                publish_refresh(stopping, &publish);
                if stopping.load(Ordering::Acquire) {
                    continue;
                }
                profiles = None;
                presets = None;
                publish_profiles(&mut profiles, &publish);
                if !stopping.load(Ordering::Acquire) {
                    publish_presets(&mut presets, &publish);
                }
            }
            Ok(Command::Set {
                id,
                setting,
                percent,
                request,
            }) => {
                if trial.is_some() {
                    publish(Event::SetResult {
                        id,
                        setting,
                        percent,
                        request,
                        result: Err(
                            "Finish the display arrangement before changing monitor controls."
                                .into(),
                        ),
                    });
                    continue;
                }
                let now = Instant::now();
                if let Some(write) = writes
                    .iter_mut()
                    .find(|write| write.id == id && write.setting == setting)
                {
                    write.percent = percent;
                    write.request = request;
                    write.deadline =
                        (now + WRITE_DELAY).min(write.first_queued + WRITE_MAX_LATENCY);
                } else {
                    writes.push(PendingWrite {
                        id,
                        setting,
                        percent,
                        request,
                        first_queued: now,
                        deadline: now + WRITE_DELAY,
                    });
                }
            }
            Ok(
                command @ (Command::Swap { .. }
                | Command::Arrange { .. }
                | Command::PreviewMode { .. }
                | Command::MakePrimary { .. }
                | Command::RestoreLayout(_)
                | Command::RestoreLayoutSlot(_)),
            ) => {
                if trial.is_some() {
                    continue;
                }
                if !flush_pending(&mut writes, stopping, |write| apply_write(write, &publish))
                    || !flush_pending(&mut audio_writes, stopping, |write| {
                        audio_write(write, &mut audio, stopping, &publish)
                    })
                {
                    continue;
                }
                let applied = match command {
                    Command::Swap {
                        expected,
                        first,
                        second,
                    } => layout::swap_expected(&expected, &first, &second),
                    Command::Arrange {
                        expected,
                        positions,
                    } => layout::arrange(&expected, &positions),
                    Command::PreviewMode {
                        expected,
                        device_name,
                        original,
                        mode,
                    } => layout::preview_mode(&expected, &device_name, original, mode),
                    Command::MakePrimary {
                        expected,
                        device_name,
                    } => layout::make_primary(&expected, &device_name),
                    Command::RestoreLayout(name) => {
                        profile_store(&mut profiles).and_then(|store| {
                            let current = layout::display_map()?;
                            let plan = store.plan(&name, &current)?;
                            if stopping.load(Ordering::Acquire) {
                                return Err("Dashboard is closing.".into());
                            }
                            layout::arrange_with_primary(
                                &plan.expected,
                                &plan.positions,
                                &plan.primary,
                            )
                        })
                    }
                    Command::RestoreLayoutSlot(slot) => {
                        profile_store(&mut profiles).and_then(|store| {
                            let current = layout::display_map()?;
                            let plan = store.plan_slot(slot, &current)?;
                            if stopping.load(Ordering::Acquire) {
                                return Err("Dashboard is closing.".into());
                            }
                            layout::arrange_with_primary(
                                &plan.expected,
                                &plan.positions,
                                &plan.primary,
                            )
                        })
                    }
                    _ => unreachable!("matched a layout command"),
                };
                match applied {
                    Ok(saved) => {
                        let deadline = Instant::now() + LAYOUT_CONFIRMATION;
                        trial = Some((saved, deadline));
                        // If Quit arrived during the display API call, roll
                        // back on the next loop before any preview-only query.
                        if stopping.load(Ordering::Acquire) {
                            continue;
                        }
                        publish(Event::LayoutPending { deadline });
                        if !stopping.load(Ordering::Acquire)
                            && let Some((saved, _)) = &mut trial
                        {
                            publish(Event::DisplayMap(saved.preview_map()));
                        }
                    }
                    Err(error) => publish_finished(Err(error), stopping, &publish),
                }
            }
            Ok(Command::ReadModes {
                expected,
                device_name,
            }) => {
                let result = if trial.is_some() {
                    Err("Finish the display preview first.".into())
                } else {
                    layout::display_modes(&expected, &device_name)
                };
                publish(Event::Modes {
                    device_name,
                    result,
                });
            }
            Ok(Command::SaveLayout { name, expected }) => {
                if trial.is_some() {
                    publish(Event::Notice(Err(
                        "Finish the display preview first.".into()
                    )));
                    continue;
                }
                let result = (|| {
                    if trial.is_some() {
                        return Err("Finish the display preview first.".into());
                    }
                    let snapshot = layout::display_map()?;
                    if snapshot.len() != expected.len()
                        || !snapshot.iter().all(|tile| expected.contains(tile))
                    {
                        return Err("Display arrangement changed. Refresh before saving.".into());
                    }
                    if stopping.load(Ordering::Acquire) {
                        return Err("Dashboard is closing.".into());
                    }
                    profile_store(&mut profiles)?.save(&name, &snapshot)?;
                    Ok(format!("Saved layout {name}."))
                })();
                if result.is_err() {
                    profiles = None;
                }
                publish(Event::Notice(result));
                publish_profiles(&mut profiles, &publish);
            }
            Ok(Command::RemoveLayout(name)) => {
                if trial.is_some() {
                    publish(Event::Notice(Err(
                        "Finish the display preview first.".into()
                    )));
                    continue;
                }
                let result = if trial.is_some() {
                    Err("Finish the display preview first.".into())
                } else {
                    profile_store(&mut profiles)
                        .and_then(|store| store.remove(&name))
                        .map(|_| format!("Removed layout {name}."))
                };
                if result.is_err() {
                    profiles = None;
                }
                publish(Event::Notice(result));
                publish_profiles(&mut profiles, &publish);
            }
            Ok(Command::SetHotkey { action, chord }) => {
                if trial.is_some() {
                    publish(Event::Notice(Err(
                        "Finish the display preview first.".into()
                    )));
                    continue;
                }
                let result = if trial.is_some() {
                    Err("Finish the display preview first.".into())
                } else {
                    profile_store(&mut profiles)
                        .and_then(|store| store.set_binding(action, chord))
                        .map(|_| "Saved shortcut.".to_owned())
                };
                if result.is_err() {
                    profiles = None;
                }
                publish(Event::Notice(result));
                publish_profiles(&mut profiles, &publish);
            }
            Ok(Command::ShiftBrightness {
                mut expected,
                delta,
            }) => {
                let result = (|| {
                    if trial.is_some() {
                        return Err("Finish the display preview first.".into());
                    }
                    if !flush_pending(&mut writes, stopping, |write| apply_write(write, &publish)) {
                        return Err("Dashboard is closing.".into());
                    }
                    // The user may have adjusted a display using its
                    // front-panel controls since the last UI refresh. Plan
                    // from fresh hardware readings, not cached slider values.
                    let current = monitors::list_brightness()?;
                    let mut observed: Vec<_> = current
                        .iter()
                        .map(|m| {
                            (
                                m.id.to_ascii_uppercase(),
                                m.device_name.to_ascii_uppercase(),
                            )
                        })
                        .collect();
                    for (id, source) in &mut expected {
                        id.make_ascii_uppercase();
                        source.make_ascii_uppercase();
                    }
                    observed.sort_unstable();
                    expected.sort_unstable();
                    if expected != observed {
                        return Err("The display inventory changed. Refresh before using linked brightness.".into());
                    }
                    if stopping.load(Ordering::Acquire) {
                        return Err("Dashboard is closing.".into());
                    }
                    let plan = crate::presets::shift_brightness(&current, delta)?;
                    let batch = plan.execute(|id, setting, percent| {
                        if stopping.load(Ordering::Acquire) {
                            return Err("Dashboard is closing; setting not changed.".into());
                        }
                        let before = current
                            .iter()
                            .find(|m| m.id.eq_ignore_ascii_case(id))
                            .and_then(|m| m.brightness)
                            .ok_or(
                                "Brightness was not available in the current linked snapshot.",
                            )?;
                        debug_assert_eq!(setting, Setting::Brightness);
                        if before == percent {
                            // The common shift was constrained to zero.
                            // A current read already confirmed the level;
                            // no need to reopen the hardware or write.
                            Ok(before)
                        } else {
                            monitors::set_linked_brightness(id, before, percent)
                        }
                    });
                    Ok((current, batch))
                })();
                publish(Event::LinkedBrightness(result));
            }
            Ok(Command::SavePreset(name)) => {
                if trial.is_some() {
                    publish(Event::PresetFinished(Err(
                        "Finish the display preview first.".into(),
                    )));
                    continue;
                }
                let result = (|| {
                    if trial.is_some() {
                        return Err("Finish the display preview first.".into());
                    }
                    if !flush_pending(&mut writes, stopping, |write| apply_write(write, &publish)) {
                        return Err("Dashboard is closing.".into());
                    }
                    let current = monitors::list()?;
                    if stopping.load(Ordering::Acquire) {
                        return Err("Dashboard is closing.".into());
                    }
                    preset_store(&mut presets)?.capture(&name, &current)?;
                    Ok(format!("Saved monitor preset {name}."))
                })();
                if result.is_err() {
                    presets = None;
                }
                publish(Event::PresetFinished(result));
                publish_presets(&mut presets, &publish);
            }
            Ok(Command::RemovePreset(name)) => {
                if trial.is_some() {
                    publish(Event::PresetFinished(Err(
                        "Finish the display preview first.".into(),
                    )));
                    continue;
                }
                let result = if trial.is_some() {
                    Err("Finish the display preview first.".into())
                } else {
                    preset_store(&mut presets)
                        .and_then(|s| s.remove(&name))
                        .map(|_| format!("Removed monitor preset {name}."))
                };
                if result.is_err() {
                    presets = None;
                }
                publish(Event::PresetFinished(result));
                publish_presets(&mut presets, &publish);
            }
            Ok(Command::ApplyPreset(name)) => {
                if trial.is_some() {
                    publish(Event::PresetFinished(Err(
                        "Finish the display preview first.".into(),
                    )));
                    continue;
                }
                let result = (|| {
                    if trial.is_some() {
                        return Err("Finish the display preview first.".into());
                    }
                    if !flush_pending(&mut writes, stopping, |write| apply_write(write, &publish)) {
                        return Err("Dashboard is closing.".into());
                    }
                    let current = monitors::list()?;
                    if stopping.load(Ordering::Acquire) {
                        return Err("Dashboard is closing.".into());
                    }
                    let preset = preset_store(&mut presets)?.find_current(&name)?;
                    let batch = preset.plan(&current)?.execute(|id, setting, percent| {
                        if stopping.load(Ordering::Acquire) {
                            Err("Dashboard is closing; setting not changed.".into())
                        } else {
                            monitors::set(id, setting, percent)
                        }
                    });
                    let count = batch.successful_count();
                    let total = batch.results.len();
                    let skipped = batch.skipped.len();
                    let first_error = batch
                        .results
                        .iter()
                        .find_map(|r| r.result.as_ref().err())
                        .or_else(|| batch.skipped.first().map(|s| &s.reason));
                    let status = format!(
                        "Preset {name}: {count}/{total} controls updated, {skipped} skipped."
                    );
                    if batch.is_partial() {
                        Err(format!(
                            "{status} {}",
                            first_error.map(String::as_str).unwrap_or("")
                        ))
                    } else {
                        Ok(status)
                    }
                })();
                // Read confirmed values after writes, before unlocking the controls.
                if trial.is_none() && !stopping.load(Ordering::Acquire) {
                    publish(match monitors::list() {
                        Ok(m) => Event::Monitors(m),
                        Err(e) => Event::Error(e),
                    });
                }
                publish(Event::PresetFinished(result));
            }
            // Production submits these directly to the dedicated scanner,
            // never through the display/audio queue.
            Ok(Command::ReadPeripherals { .. } | Command::CancelPeripherals) => {}
            Ok(Command::ReadAudio) => {
                if trial.is_none() {
                    // An explicit read after a slider change must observe the
                    // queued write before it snapshots the endpoint state.
                    if !flush_pending(&mut audio_writes, stopping, |write| {
                        audio_write(write, &mut audio, stopping, &publish)
                    }) {
                        continue;
                    }
                    publish(Event::Audio(read_audio(&mut audio)));
                } else {
                    publish(Event::Audio(
                        Err("Finish the display preview first.".into()),
                    ));
                }
            }
            Ok(Command::SetAudioVolume {
                id,
                percent,
                request,
            }) => {
                if trial.is_some() {
                    publish(Event::AudioVolume {
                        id,
                        percent,
                        request,
                        result: Err("Finish the display preview first.".into()),
                    });
                    continue;
                }
                let now = Instant::now();
                if let Some(write) = audio_writes.iter_mut().find(|write| write.id == id) {
                    write.percent = percent;
                    write.request = request;
                    write.deadline =
                        (now + WRITE_DELAY).min(write.first_queued + WRITE_MAX_LATENCY);
                } else {
                    audio_writes.push(PendingAudio {
                        id,
                        percent,
                        request,
                        first_queued: now,
                        deadline: now + WRITE_DELAY,
                    });
                }
            }
            Ok(Command::SetAudioMute { id, muted }) => {
                let result = if trial.is_some() {
                    Err("Finish the display preview first.".into())
                } else {
                    // Preserve the user's explicit action order. Do not let
                    // mute overtake a queued volume change or combine slider
                    // requests from opposite sides of this action.
                    if !flush_pending(&mut audio_writes, stopping, |write| {
                        audio_write(write, &mut audio, stopping, &publish)
                    }) {
                        continue;
                    }
                    with_audio_controller(&mut audio, |a| a.set_mute(&id, muted, stopping))
                };
                publish(Event::AudioMute { id, muted, result });
            }
            Ok(Command::ReadDdc { id }) => {
                let result = if trial.is_some() {
                    Err("Finish the display preview first.".into())
                } else {
                    monitors::ddc_controls(&id)
                };
                publish(Event::Ddc { id, result });
            }
            Ok(Command::SetDdc { id, control, value }) => {
                let result = if trial.is_some() {
                    Err("Finish the display preview first.".into())
                } else {
                    if !flush_pending(&mut writes, stopping, |write| apply_write(write, &publish)) {
                        continue;
                    }
                    monitors::set_ddc(&id, control, value)
                };
                // Color mode can change continuous settings or lock them.
                // Snapshot the affected monitor's values while controls are
                // still marked busy, even if the color request returned an
                // error after doing work. Never scan after an input switch
                // or during an active display trial.
                let readback = (trial.is_none()
                    && !stopping.load(Ordering::Acquire)
                    && control == crate::ddc_controls::Control::ColorPreset)
                    .then(|| monitors::ddc_readback(&id));
                publish(Event::DdcChanged {
                    id,
                    control,
                    result,
                    readback,
                });
            }
            Ok(Command::KeepLayout) => {
                if let Some((saved, deadline)) = trial.take() {
                    // recv_timeout and a Keep click can race at the boundary.
                    // Never persist a preview after its deadline.
                    let result = if Instant::now() >= deadline {
                        timeout(&saved)
                    } else {
                        saved.save_trial(deadline, stopping).map_err(|error| {
                            match saved.restore() {
                                Ok(()) => format!("{error} Previous arrangement restored."),
                                Err(restore_error) => format!("{error} {restore_error}"),
                            }
                        })
                    };
                    publish_finished(result, stopping, &publish);
                }
            }
            Ok(Command::RevertLayout) => {
                if let Some((saved, _)) = trial.take() {
                    publish_finished(saved.restore(), stopping, &publish);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                if let Some((saved, _)) = trial {
                    let _ = saved.restore();
                }
                break;
            }
        }
    }
}
