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

/// The launch adapter passes resolved executable paths, not merely a window
/// class or package label. Unknown access is intentionally a normal reopen:
/// a path difference establishes another extracted location, not its version.
pub fn other_copy_notice(
    launched: Option<&std::path::Path>,
    running: Option<&std::path::Path>,
    launched_version: &str,
) -> Option<String> {
    let (launched, running) = (launched?, running?);
    if launched == running {
        return None;
    }
    // The canonical paths normally have actual filesystem casing. Be
    // conservative for ASCII casing differences; they need not be distinct
    // on a default Windows volume. Do not infer a version from a file name.
    if launched
        .as_os_str()
        .eq_ignore_ascii_case(running.as_os_str())
    {
        return None;
    }
    Some(format!(
        "Another extracted copy of Kaiju's Dashboard is already running. You opened v{launched_version}, but the existing dashboard was reopened instead.\n\nTo use this copy, choose Quit from its tray icon (closing the window only hides it), then open this executable again. No startup setting was changed."
    ))
}

#[cfg(windows)]
pub fn running_executable(process_id: u32) -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
        },
    };
    // Read-only process information; never request terminate/write rights.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id) };
    if process.is_null() {
        return None;
    }
    let mut buffer = vec![0u16; 32_768];
    let mut length = buffer.len() as u32;
    let success =
        unsafe { QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut length) };
    unsafe { CloseHandle(process) };
    if success == 0 || length == 0 || length as usize >= buffer.len() {
        return None;
    }
    let path = std::path::PathBuf::from(std::ffi::OsString::from_wide(&buffer[..length as usize]));
    // Canonicalize both executable paths in the caller to avoid false
    // notifications from short names, aliases or junctions. Failure is
    // unknown (no notice), not proof of another executable.
    Some(path)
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
    fn different_extracted_location_is_explained_without_claiming_its_version() {
        use std::path::Path;
        let old = Path::new(r"D:\Old\dashboard.exe");
        let new = Path::new(r"C:\New\dashboard.exe");
        let notice = other_copy_notice(Some(new), Some(old), "0.1.9").unwrap();
        assert!(notice.contains("v0.1.9"));
        assert!(notice.contains("Another extracted copy"));
        assert!(notice.contains("Quit"));
        assert!(notice.contains("No startup setting was changed"));
        assert!(!notice.contains(&old.display().to_string()));
        assert!(!notice.contains(&new.display().to_string()));
        assert!(!notice.contains("old version"));
    }

    #[test]
    fn same_copy_and_unobservable_process_reopen_without_warning() {
        use std::path::Path;
        let running = Path::new(r"C:\Apps\dashboard.exe");
        let same = Path::new(r"c:\apps\DASHBOARD.EXE");
        assert!(other_copy_notice(Some(running), Some(running), "0.1.9").is_none());
        assert!(other_copy_notice(Some(running), Some(same), "0.1.9").is_none());
        assert!(other_copy_notice(Some(running), None, "0.1.9").is_none());
        assert!(other_copy_notice(None, Some(running), "0.1.9").is_none());
    }

    #[test]
    fn mutex_error_is_not_masked_as_a_successful_handoff() {
        let result =
            await_instance::<u32>(|| Err("mutex unavailable".into()), || panic!("no retry"));
        assert_eq!(result, Err("mutex unavailable".into()));
    }
}
