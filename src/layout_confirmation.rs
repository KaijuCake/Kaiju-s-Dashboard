//! Prepare/verify separately from the persistent operation so a slow driver
//! query cannot turn an acknowledged but expired Keep into a saved layout.
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

pub(super) fn commit_before<T>(
    deadline: Instant,
    stopping: &AtomicBool,
    now: impl Fn() -> Instant,
    prepare: impl FnOnce() -> Result<T, String>,
    persist: impl FnOnce(T) -> Result<(), String>,
) -> Result<(), String> {
    let check = || -> Result<(), String> {
        if stopping.load(Ordering::Acquire) {
            return Err("Dashboard is closing. The preview was not saved.".into());
        }
        if now() >= deadline {
            return Err("The confirmation timed out before Windows could save the preview.".into());
        }
        Ok(())
    };
    check()?;
    let verified = prepare()?;
    // The native Read/Validate/Recapture may take time. Recheck immediately
    // before invoking the irreversible persistence API, not just on click.
    check()?;
    persist(verified)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, time::Duration};

    #[test]
    fn keep_expiring_during_preparation_never_calls_persist() {
        let start = Instant::now();
        let deadline = start + Duration::from_secs(15);
        let current = Cell::new(start);
        let closing = AtomicBool::new(false);
        let prepared = Cell::new(false);
        let persisted = Cell::new(false);
        let result = commit_before(
            deadline,
            &closing,
            || current.get(),
            || {
                prepared.set(true);
                current.set(deadline);
                Ok(42)
            },
            |_| {
                persisted.set(true);
                Ok(())
            },
        );
        assert!(result.unwrap_err().contains("timed out"));
        assert!(prepared.get());
        assert!(!persisted.get());
    }

    #[test]
    fn expired_or_closing_keep_is_not_prepared_and_shutdown_during_query_is_not_saved() {
        let now = Instant::now();
        let closing = AtomicBool::new(false);
        assert!(
            commit_before(
                now,
                &closing,
                || now,
                || panic!("expired keep prepared"),
                |_: ()| panic!("expired keep persisted")
            )
            .is_err()
        );
        let deadline = now + Duration::from_secs(15);
        let result = commit_before(
            deadline,
            &closing,
            || now,
            || {
                closing.store(true, Ordering::Release);
                Ok(())
            },
            |_| panic!("closed dashboard persisted"),
        );
        assert!(result.unwrap_err().contains("closing"));
        assert!(
            commit_before(
                deadline,
                &closing,
                || now,
                || panic!("closing dashboard prepared"),
                |_: ()| panic!("closing dashboard persisted")
            )
            .is_err()
        );
    }

    #[test]
    fn verified_in_time_payload_persists_once_and_failed_verification_never_saves() {
        let now = Instant::now();
        let deadline = now + Duration::from_secs(15);
        let closing = AtomicBool::new(false);
        let writes = Cell::new(0);
        assert_eq!(
            commit_before(
                deadline,
                &closing,
                || now,
                || Ok("verified CCD"),
                |payload| {
                    assert_eq!(payload, "verified CCD");
                    writes.set(writes.get() + 1);
                    Ok(())
                },
            ),
            Ok(())
        );
        assert_eq!(writes.get(), 1);
        assert_eq!(
            commit_before(
                deadline,
                &closing,
                || now,
                || Err("topology changed".into()),
                |_: ()| panic!("failed verification saved")
            ),
            Err("topology changed".into())
        );
    }
}
