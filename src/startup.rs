//! Optional per-user sign-in registration. Off by default; the only write
//! is an explicit UI toggle. Windows retains control of Startup Apps.
//! https://learn.microsoft.com/windows/win32/setupapi/run-and-runonce-registry-keys
use std::ffi::{OsStr, OsString};

const FLAG: &str = "--startup";
const MAX_COMMAND_UNITS: usize = 259;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StartupState {
    Off,
    Current,
    OtherCopy,
}

impl StartupState {
    pub fn enabled(self) -> bool {
        self != Self::Off
    }
}

/// Only an exact sign-in command starts hidden. Normal launches always
/// open an existing dashboard or show the new one.
pub fn launch_hidden(args: impl IntoIterator<Item = OsString>) -> bool {
    let mut args = args.into_iter();
    let _exe = args.next();
    args.next().as_deref() == Some(OsStr::new(FLAG)) && args.next().is_none()
}

fn command_for_path(path: &str) -> Result<String, String> {
    // current_exe can use the Windows extended-length prefix. Run values
    // have a short documented command limit, so use the ordinary drive path.
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    let bytes = path.as_bytes();
    let local_absolute = bytes.len() >= 4
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    if !local_absolute
        || path.chars().any(|c| c == '"' || c.is_control())
        || !path.to_ascii_lowercase().ends_with(".exe")
    {
        return Err("Startup needs a valid local Windows executable path.".into());
    }
    let cmd = format!("\"{path}\" {FLAG}");
    if cmd.encode_utf16().count() > MAX_COMMAND_UNITS {
        return Err("The executable path is too long for Windows startup. Move the extracted app to a shorter folder.".into());
    }
    Ok(cmd)
}

fn classify(entry: Option<&str>, current: &str) -> Result<StartupState, String> {
    let Some(entry) = entry else {
        return Ok(StartupState::Off);
    };
    if entry == current {
        return Ok(StartupState::Current);
    }
    let path = entry
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix("\" --startup"));
    if path.and_then(|p| command_for_path(p).ok()).as_deref() == Some(entry) {
        return Ok(StartupState::OtherCopy);
    }
    Err("Unexpected startup registration. Nothing was changed; review Windows Startup Apps.".into())
}

#[derive(Debug, Eq, PartialEq)]
enum Mutation {
    None,
    Register,
    Remove,
}

fn decide(entry: Option<&str>, command: &str, enabled: bool) -> Result<Mutation, String> {
    match (classify(entry, command)?, enabled) {
        (StartupState::Off, true) => Ok(Mutation::Register),
        (StartupState::Current, false) | (StartupState::OtherCopy, false) => Ok(Mutation::Remove),
        (StartupState::OtherCopy, true) => {
            Err("Startup points at another copy. Turn it off before enabling this copy.".into())
        }
        _ => Ok(Mutation::None),
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ptr::null_mut;
    use windows_sys::{
        Win32::{
            Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS},
            System::Registry::{
                HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW,
                RegSetKeyValueW,
            },
        },
        core::w,
    };

    const KEY: windows_sys::core::PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    const VALUE: windows_sys::core::PCWSTR = w!("KaijuCake.Dashboard");

    fn current_command() -> Result<String, String> {
        let path = std::env::current_exe()
            .map_err(|e| format!("Could not find the dashboard executable: {e}"))?;
        command_for_path(
            path.to_str()
                .ok_or("The executable path is not valid Unicode.")?,
        )
    }

    fn read_entry() -> Result<Option<String>, String> {
        // No writes and no unbounded registry-supplied allocation.
        let mut data = [0u16; MAX_COMMAND_UNITS + 1];
        let mut size = std::mem::size_of_val(&data) as u32;
        let result = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                KEY,
                VALUE,
                RRF_RT_REG_SZ,
                null_mut(),
                data.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if matches!(result, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) {
            return Ok(None);
        }
        if result != ERROR_SUCCESS {
            return Err(format!(
                "Could not read startup registration (Windows error {result})."
            ));
        }
        let len = size as usize / 2;
        if size % 2 != 0
            || len == 0
            || len > data.len()
            || data[len - 1] != 0
            || data[..len - 1].contains(&0)
        {
            return Err("Invalid startup registration. Nothing was changed.".into());
        }
        String::from_utf16(&data[..len - 1])
            .map(Some)
            .map_err(|_| "Invalid startup registration. Nothing was changed.".into())
    }

    pub fn state() -> Result<StartupState, String> {
        let command = current_command()?;
        classify(read_entry()?.as_deref(), &command)
    }

    pub fn set_enabled(enabled: bool) -> Result<StartupState, String> {
        let command = current_command()?;
        let entry = read_entry()?;
        let mutation = decide(entry.as_deref(), &command, enabled)?;
        // Recheck after classification; never silently replace a changed
        // or unknown command. We own only this single named HKCU value.
        if read_entry()? != entry {
            return Err("Startup registration changed. Try again; nothing was overwritten.".into());
        }
        let result = match mutation {
            Mutation::None => ERROR_SUCCESS,
            Mutation::Register => {
                let data: Vec<u16> = command.encode_utf16().chain([0]).collect();
                unsafe {
                    RegSetKeyValueW(
                        HKEY_CURRENT_USER,
                        KEY,
                        VALUE,
                        REG_SZ,
                        data.as_ptr().cast(),
                        (data.len() * 2) as u32,
                    )
                }
            }
            Mutation::Remove => unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, KEY, VALUE) },
        };
        if result != ERROR_SUCCESS {
            return Err(format!(
                "Could not change startup registration (Windows error {result})."
            ));
        }
        let verified = state()?;
        if verified
            != if enabled {
                StartupState::Current
            } else {
                StartupState::Off
            }
        {
            return Err("Windows did not confirm the startup change. Review Startup Apps.".into());
        }
        Ok(verified)
    }
}
#[cfg(windows)]
pub use platform::{set_enabled, state};

#[cfg(test)]
mod tests {
    use super::*;

    fn signed_in(path: &str) -> String {
        command_for_path(path).unwrap()
    }

    #[test]
    fn startup_is_opt_in_and_normal_launches_do_not_hide() {
        let current = signed_in(r"C:\Apps With Spaces\kaijus-dashboard.exe");
        assert_eq!(classify(None, &current), Ok(StartupState::Off));
        assert_eq!(decide(None, &current, false), Ok(Mutation::None));
        assert_eq!(decide(None, &current, true), Ok(Mutation::Register));
        assert_eq!(decide(Some(&current), &current, true), Ok(Mutation::None));
        assert_eq!(
            decide(Some(&current), &current, false),
            Ok(Mutation::Remove)
        );
        assert!(!launch_hidden(["app.exe"].map(OsString::from)));
        assert!(launch_hidden(["app.exe", "--startup"].map(OsString::from)));
        assert!(!launch_hidden(
            ["app.exe", "--startup", "extra"].map(OsString::from)
        ));
    }

    #[test]
    fn quotes_exact_executable_without_shell_or_unexpected_arguments() {
        let cmd = signed_in(r"C:\Apps With Spaces\Kaiju's 🖥 Dashboard.exe");
        assert_eq!(
            cmd,
            r#""C:\Apps With Spaces\Kaiju's 🖥 Dashboard.exe" --startup"#
        );
        assert!(command_for_path(r#"C:\bad"command.exe"#).is_err());
        assert!(command_for_path("relative.exe").is_err());
        assert!(command_for_path(r"\\server\share\app.exe").is_err());
        assert!(command_for_path(&format!("C:\\{}\\app.exe", "x".repeat(260))).is_err());
    }

    #[test]
    fn prior_portable_copy_can_be_removed_but_unknown_commands_are_left_alone() {
        let current = signed_in(r"C:\New\kaijus-dashboard.exe");
        let old = signed_in(r"D:\Old\kaijus-dashboard.exe");
        assert_eq!(classify(Some(&old), &current), Ok(StartupState::OtherCopy));
        assert!(decide(Some(&old), &current, true).is_err());
        assert_eq!(decide(Some(&old), &current, false), Ok(Mutation::Remove));
        for unexpected in [
            "other.exe",
            "cmd.exe /c something",
            "\"C:\\other.exe\" --different",
        ] {
            assert!(decide(Some(unexpected), &current, true).is_err());
            assert!(decide(Some(unexpected), &current, false).is_err());
        }
    }
}
