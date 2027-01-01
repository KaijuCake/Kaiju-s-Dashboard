//! Bounded startup handoff policy, independent of Windows and hardware.
use std::time::Duration;

pub const RETRY_DELAY: Duration = Duration::from_millis(100);
const RETRY_COUNT: usize = 30;

pub enum Attempt<T> {
    Primary(T),
    Forwarded,
    Retry,
}

/// Returns the newly acquired primary handle, or no handle if the request
/// was forwarded to the existing window. A failure never starts a second app.
pub fn await_instance<T>(
    mut attempt: impl FnMut() -> Result<Attempt<T>, String>,
    mut pause: impl FnMut(),
) -> Result<Option<T>, String> {
    for retry in 0..=RETRY_COUNT {
        match attempt()? {
            Attempt::Primary(handle) => return Ok(Some(handle)),
            Attempt::Forwarded => return Ok(None),
            Attempt::Retry if retry < RETRY_COUNT => pause(),
            Attempt::Retry => break,
        }
    }
    Err("Another dashboard is starting or closing and could not be reopened yet. Try again in a moment, or quit the previous tray instance before launching a new version.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[test]
    fn only_new_primary_launches_a_dashboard() {
        let result = await_instance(|| Ok(Attempt::Primary(7)), || panic!("no retry"));
        assert_eq!(result, Ok(Some(7)));
    }

    #[test]
    fn forwards_to_existing_window_once_it_is_ready() {
        let mut attempts =
            VecDeque::from([Attempt::Retry, Attempt::<u32>::Retry, Attempt::Forwarded]);
        let mut pauses = 0;
        let result = await_instance(|| Ok(attempts.pop_front().unwrap()), || pauses += 1);
        assert_eq!(result, Ok(None));
        assert_eq!(pauses, 2);
        assert!(attempts.is_empty());
    }

    #[test]
    fn relaunch_can_become_primary_after_old_instance_exits() {
        let mut attempts = VecDeque::from([Attempt::Retry, Attempt::Primary(42)]);
        let result = await_instance(|| Ok(attempts.pop_front().unwrap()), || {});
        assert_eq!(result, Ok(Some(42)));
    }

    #[test]
    fn unresponsive_window_yields_a_bounded_error_not_duplicate_instance() {
        let mut calls = 0;
        let mut pauses = 0;
        let result = await_instance::<u32>(
            || {
                calls += 1;
                Ok(Attempt::Retry)
            },
            || pauses += 1,
        );
        assert!(result.unwrap_err().contains("could not be reopened"));
        assert_eq!(calls, RETRY_COUNT + 1);
        assert_eq!(pauses, RETRY_COUNT);
        assert_eq!(RETRY_DELAY * RETRY_COUNT as u32, Duration::from_secs(3));
    }

    #[test]
    fn mutex_error_is_not_masked_as_a_successful_handoff() {
        let result =
            await_instance::<u32>(|| Err("mutex unavailable".into()), || panic!("no retry"));
        assert_eq!(result, Err("mutex unavailable".into()));
    }
}
