use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::layout::{self, Layout};
use crate::model::{Command, Event, Setting};
use crate::monitors;

const WRITE_DELAY: Duration = Duration::from_millis(100);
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

fn run(commands: Receiver<Command>, publish: impl Fn(Event)) {
    let mut writes: Vec<PendingWrite> = Vec::new();
    let mut trial: Option<(Layout, Instant)> = None;
    loop {
        let now = Instant::now();
        if trial.as_ref().is_some_and(|(_, deadline)| *deadline <= now) {
            let (saved, _) = trial.take().expect("trial is pending");
            let result = saved.restore().and(Err(
                "Previous arrangement restored. The confirmation timed out.".into(),
            ));
            publish(Event::LayoutFinished(result));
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
                for write in writes.drain(..) {
                    apply_write(write, &publish);
                }
                publish(match monitors::list() {
                    Ok(monitors) => Event::Monitors(monitors),
                    Err(error) => Event::Error(error),
                });
            }
            Ok(Command::Set {
                id,
                setting,
                percent,
            }) => {
                if let Some(write) = writes
                    .iter_mut()
                    .find(|write| write.id == id && write.setting == setting)
                {
                    write.percent = percent;
                } else {
                    writes.push(PendingWrite {
                        id,
                        setting,
                        percent,
                        deadline: Instant::now() + WRITE_DELAY,
                    });
                }
            }
            Ok(Command::Swap { first, second }) => {
                if trial.is_some() {
                    continue;
                }
                for write in writes.drain(..) {
                    apply_write(write, &publish);
                }
                match layout::swap(&first, &second) {
                    Ok(saved) => {
                        trial = Some((saved, Instant::now() + LAYOUT_CONFIRMATION));
                        publish(Event::LayoutPending);
                    }
                    Err(error) => publish(Event::LayoutFinished(Err(error))),
                }
            }
            Ok(Command::KeepLayout) => {
                if let Some((saved, _)) = trial.take() {
                    let result = saved.save_trial().map_err(|error| match saved.restore() {
                        Ok(()) => format!("{error} Previous arrangement restored."),
                        Err(restore_error) => format!("{error} {restore_error}"),
                    });
                    publish(Event::LayoutFinished(result));
                }
            }
            Ok(Command::RevertLayout) => {
                if let Some((saved, _)) = trial.take() {
                    publish(Event::LayoutFinished(saved.restore()));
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
