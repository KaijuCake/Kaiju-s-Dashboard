use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::layout::{self, Layout};
use crate::model::{Command, Event, Setting};
use crate::monitors;

// Sliders update optimistically in the UI, while the worker coalesces a burst
// into one hardware write. Bound the delay even during a long continuous
// drag, since DDC/CI devices may react slowly to repeated commands.
const WRITE_DELAY: Duration = Duration::from_millis(90);
const WRITE_MAX_LATENCY: Duration = Duration::from_millis(250);
const LAYOUT_CONFIRMATION: Duration = Duration::from_secs(15);

pub struct Worker {
    commands: Option<Sender<Command>>,
    events: Receiver<Event>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    pub fn new(wake: impl Fn() + Send + 'static) -> Self {
        let (commands, queue) = mpsc::channel();
        let (outbox, events) = mpsc::channel();
        let thread = thread::spawn(move || {
            run(queue, |event| {
                if outbox.send(event).is_ok() {
                    wake();
                }
            });
        });
        Self {
            commands: Some(commands),
            events,
            thread: Some(thread),
        }
    }

    pub fn submit(&self, command: Command) {
        if let Some(commands) = &self.commands {
            let _ = commands.send(command);
        }
    }

    pub fn try_recv(&self) -> Option<Event> {
        self.events.try_recv().ok()
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.commands.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct PendingWrite {
    id: String,
    setting: Setting,
    percent: u8,
    first_queued: Instant,
    deadline: Instant,
}

fn apply_write(write: PendingWrite, publish: &impl Fn(Event)) {
    let PendingWrite {
        id,
        setting,
        percent,
        ..
    } = write;
    let result = monitors::set(&id, setting, percent);
    publish(Event::SetResult {
        id,
        setting,
        percent,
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

fn run(commands: Receiver<Command>, publish: impl Fn(Event)) {
    let mut writes: Vec<PendingWrite> = Vec::new();
    let mut trial: Option<(Layout, Instant)> = None;
    let mut deferred_refresh = false;
    loop {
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
            publish_refresh(&publish);
            continue;
        }
        if let Some(index) = writes.iter().position(|write| write.deadline <= now) {
            apply_write(writes.remove(index), &publish);
            continue;
        }

        let next_deadline = writes
            .iter()
            .map(|write| write.deadline)
            .chain(trial.iter().map(|(_, deadline)| *deadline))
            .min();
        let command = if let Some(deadline) = next_deadline {
            commands.recv_timeout(deadline.saturating_duration_since(now))
        } else {
            commands.recv().map_err(|_| RecvTimeoutError::Disconnected)
        };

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
                publish_refresh(&publish);
            }
            Ok(Command::Set {
                id,
                setting,
                percent,
            }) => {
                if trial.is_some() {
                    publish(Event::SetResult {
                        id,
                        setting,
                        percent,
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
                    write.deadline =
                        (now + WRITE_DELAY).min(write.first_queued + WRITE_MAX_LATENCY);
                } else {
                    writes.push(PendingWrite {
                        id,
                        setting,
                        percent,
                        first_queued: now,
                        deadline: now + WRITE_DELAY,
                    });
                }
            }
            Ok(command @ (Command::Swap { .. } | Command::Arrange { .. })) => {
                if trial.is_some() {
                    continue;
                }
                for write in writes.drain(..) {
                    apply_write(write, &publish);
                }
                let applied = match command {
                    Command::Swap { first, second } => layout::swap(&first, &second),
                    Command::Arrange {
                        expected,
                        positions,
                    } => layout::arrange(&expected, &positions),
                    _ => unreachable!("matched a layout command"),
                };
                match applied {
                    Ok(saved) => {
                        trial = Some((saved, Instant::now() + LAYOUT_CONFIRMATION));
                        publish(Event::LayoutPending);
                        if let Some((saved, _)) = &trial {
                            publish(Event::DisplayMap(saved.preview_map()));
                        }
                    }
                    Err(error) => publish_finished(Err(error), &publish),
                }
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
