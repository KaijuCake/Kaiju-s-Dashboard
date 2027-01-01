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
fn read_peripheral_snapshot() -> Result<crate::peripherals::PeripheralSnapshot, String> {
    use crate::peripherals::PeripheralSnapshot;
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
    let native = crate::peripheral_windows::scan();
    let direct = crate::logitech_windows::scan(native.as_deref().unwrap_or(&[]));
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
// cancellation is immediate for queued work; the in-progress Windows call
// may finish later, but its result is discarded. The serial invalidates a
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
                let result = read_peripheral_snapshot();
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

fn publish_finished(result: Result<(), String>, publish: &impl Fn(Event)) {
    publish(Event::LayoutFinished(result));
    publish_map(publish);
}

fn publish_refresh(publish: &impl Fn(Event)) {
    publish_map(publish);
    publish(match monitors::list() {
        Ok(monitors) => Event::Monitors(monitors),
        Err(error) => Event::Error(error),
    });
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
fn audio_controller(controller: &mut Option<AudioController>) -> Result<&AudioController, String> {
    if controller.is_none() {
        *controller = Some(AudioController::new()?);
    }
    Ok(controller.as_ref().expect("initialized"))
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
fn publish_audio(controller: &mut Option<AudioController>, publish: &impl Fn(Event)) {
    let result = audio_controller(controller).and_then(|a| a.enumerate());
    if result.is_err() {
        *controller = None;
    }
    publish(Event::Audio(result));
}
fn audio_write(
    write: PendingAudio,
    controller: &mut Option<AudioController>,
    publish: &impl Fn(Event),
) {
    let result = audio_controller(controller).and_then(|a| {
        a.set_volume(&write.id, write.percent)?;
        a.read_state(&write.id).map(|(volume, _)| volume)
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
            publish_finished(timeout(&saved), &publish);
            continue;
        }
        if deferred_refresh && trial.is_none() {
            deferred_refresh = false;
            for write in writes.drain(..) {
                apply_write(write, &publish);
            }
            for write in audio_writes.drain(..) {
                audio_write(write, &mut audio, &publish);
            }
            publish_audio(&mut audio, &publish);
            publish_refresh(&publish);
            profiles = None;
            presets = None;
            publish_profiles(&mut profiles, &publish);
            publish_presets(&mut presets, &publish);
            continue;
        }
        if let Some(index) = audio_writes.iter().position(|write| write.deadline <= now) {
            audio_write(audio_writes.remove(index), &mut audio, &publish);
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
                for write in writes.drain(..) {
                    apply_write(write, &publish);
                }
                for write in audio_writes.drain(..) {
                    audio_write(write, &mut audio, &publish);
                }
                publish_audio(&mut audio, &publish);
                publish_refresh(&publish);
                profiles = None;
                presets = None;
                publish_profiles(&mut profiles, &publish);
                publish_presets(&mut presets, &publish);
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
                for write in writes.drain(..) {
                    apply_write(write, &publish);
                }
                for write in audio_writes.drain(..) {
                    audio_write(write, &mut audio, &publish);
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
                        publish(Event::LayoutPending { deadline });
                        if let Some((saved, _)) = &trial {
                            publish(Event::DisplayMap(saved.preview_map()));
                        }
                    }
                    Err(error) => publish_finished(Err(error), &publish),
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
                    for write in writes.drain(..) {
                        apply_write(write, &publish);
                    }
                    let current = monitors::list()?;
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
                    for write in writes.drain(..) {
                        apply_write(write, &publish);
                    }
                    let current = monitors::list()?;
                    let preset = preset_store(&mut presets)?.find_current(&name)?;
                    let batch = preset.plan(&current)?.execute(monitors::set);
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
                if trial.is_none() {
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
                    for write in audio_writes.drain(..) {
                        audio_write(write, &mut audio, &publish);
                    }
                    publish_audio(&mut audio, &publish);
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
                    for write in audio_writes.drain(..) {
                        audio_write(write, &mut audio, &publish);
                    }
                    audio_controller(&mut audio).and_then(|a| {
                        a.set_mute(&id, muted)?;
                        a.read_state(&id).map(|(_, mute)| mute)
                    })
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
                    for write in writes.drain(..) {
                        apply_write(write, &publish);
                    }
                    monitors::set_ddc(&id, control, value)
                };
                // Color mode can change continuous settings or lock them.
                // Snapshot the affected monitor's values while controls are
                // still marked busy, even if the color request returned an
                // error after doing work. Never scan after an input switch
                // or during an active display trial.
                let readback = (trial.is_none()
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
                        saved.save_trial().map_err(|error| match saved.restore() {
                            Ok(()) => format!("{error} Previous arrangement restored."),
                            Err(restore_error) => format!("{error} {restore_error}"),
                        })
                    };
                    publish_finished(result, &publish);
                }
            }
            Ok(Command::RevertLayout) => {
                if let Some((saved, _)) = trial.take() {
                    publish_finished(saved.restore(), &publish);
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
