//! Persistent opt-in inherited from the old battery notification icon.
//! The exact v1 file/values remain compatible with the new visible widget;
//! no second notification icon, registry or shell layout changes live here.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const PREF_OFF: &[u8] = b"KDJBAT01\n0\n";
const PREF_ON: &[u8] = b"KDJBAT01\n1\n";
const PREF_LIMIT: u64 = 64;
static TEMP_ID: AtomicU64 = AtomicU64::new(0);

fn read_bytes(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Could not read battery tray preference: {e}")),
    };
    let mut bytes = Vec::new();
    file.take(PREF_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Could not read battery tray preference: {e}"))?;
    if bytes.len() as u64 > PREF_LIMIT {
        return Err(
            "Battery tray preference is larger than expected. Nothing was overwritten.".into(),
        );
    }
    Ok(Some(bytes))
}

#[derive(Debug)]
pub(crate) struct Preference {
    path: PathBuf,
    loaded: Option<Vec<u8>>,
    enabled: bool,
}

impl Preference {
    #[cfg(windows)]
    pub(crate) fn load_default() -> Result<Self, String> {
        Self::load_named_default("peripheral-tray.v1")
    }

    #[cfg(windows)]
    pub(crate) fn load_floating_default() -> Result<Self, String> {
        Self::load_named_default("peripheral-floating.v1")
    }

    #[cfg(windows)]
    fn load_named_default(filename: &str) -> Result<Self, String> {
        let local = std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .ok_or("Windows did not provide an app-data directory for the battery tray.")?;
        let local = PathBuf::from(local);
        if !local.is_absolute() {
            return Err("Windows local app-data directory is not absolute.".into());
        }
        Self::load(local.join("KaijusDashboard").join(filename))
    }

    fn load(path: PathBuf) -> Result<Self, String> {
        let loaded = read_bytes(&path)?;
        let enabled = match loaded.as_deref() {
            None | Some(PREF_OFF) => false,
            Some(PREF_ON) => true,
            _ => {
                return Err(
                    "Invalid or newer battery tray preference. Nothing was overwritten.".into(),
                );
            }
        };
        Ok(Self {
            path,
            loaded,
            enabled,
        })
    }

    pub(crate) fn enabled(&self) -> bool {
        self.enabled
    }

    pub(crate) fn set(&mut self, enabled: bool) -> Result<(), String> {
        if enabled == self.enabled {
            // Even an idempotent write must not claim success using stale
            // cached preference state. Do not rewrite unchanged settings.
            return if read_bytes(&self.path)? == self.loaded {
                Ok(())
            } else {
                Err("Battery tray preference changed on disk. Restart the dashboard before saving. Nothing was overwritten.".into())
            };
        }
        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or("Could not resolve battery tray preference folder.")?;
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create battery tray preference folder: {e}"))?;
        // Match existing profile store locking. Never overwrite stale or
        // unknown settings, or wait behind another dashboard session.
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.path.with_extension("v1.lock"))
            .map_err(|e| format!("Could not open battery tray preference lock: {e}"))?;
        lock.try_lock()
            .map_err(|e| format!("Battery tray preference is busy: {e}"))?;
        if read_bytes(&self.path)? != self.loaded {
            return Err("Battery tray preference changed on disk. Restart the dashboard before saving. Nothing was overwritten.".into());
        }
        let data = if enabled { PREF_ON } else { PREF_OFF };
        let (mut file, temporary) = loop {
            let n = TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let temporary = parent.join(format!(".battery-tray-{}-{n}.tmp", std::process::id()));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
            {
                Ok(file) => break (file, temporary),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(format!(
                        "Could not create a temporary battery tray preference: {e}"
                    ));
                }
            }
        };
        let result = (|| {
            file.write_all(data)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temporary, &self.path)
        })();
        if let Err(e) = result {
            let _ = fs::remove_file(&temporary);
            return Err(format!(
                "Could not save battery tray preference. Previous settings were preserved: {e}"
            ));
        }
        self.loaded = Some(data.to_vec());
        self.enabled = enabled;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let n = TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("kaiju-tray-test-{}-{n}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn pref(&self) -> PathBuf {
            self.0.join("peripheral-tray.v1")
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn preference_defaults_off_and_roundtrips_without_touching_other_files() {
        let temp = Temp::new();
        let path = temp.pref();
        let other = temp.0.join("layout-profiles.v1");
        fs::write(&other, b"keep me").unwrap();
        let mut pref = Preference::load(path.clone()).unwrap();
        assert!(!pref.enabled());
        assert!(!path.exists());
        pref.set(true).unwrap();
        assert!(Preference::load(path.clone()).unwrap().enabled());
        pref.set(false).unwrap();
        assert!(!Preference::load(path).unwrap().enabled());
        assert_eq!(fs::read(other).unwrap(), b"keep me");
    }

    #[test]
    fn floating_permission_is_separate_and_off_by_default() {
        let temp = Temp::new();
        let tray = temp.pref();
        let float = temp.0.join("peripheral-floating.v1");
        let mut main = Preference::load(tray.clone()).unwrap();
        let mut floating = Preference::load(float.clone()).unwrap();
        assert!(!main.enabled() && !floating.enabled());
        main.set(true).unwrap();
        assert!(!Preference::load(float.clone()).unwrap().enabled());
        floating.set(true).unwrap();
        main.set(false).unwrap();
        assert!(Preference::load(float).unwrap().enabled());
        assert!(!Preference::load(tray).unwrap().enabled());
    }

    #[test]
    fn old_secondary_icon_opt_in_migrates_without_rewriting_file() {
        let temp = Temp::new();
        let path = temp.pref();
        // Exact bytes from the old optional notification-area icon.
        fs::write(&path, b"KDJBAT01\n1\n").unwrap();
        let mut pref = Preference::load(path.clone()).unwrap();
        assert!(pref.enabled());
        assert_eq!(fs::read(&path).unwrap(), b"KDJBAT01\n1\n");
        pref.set(false).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"KDJBAT01\n0\n");
    }

    #[test]
    fn stale_session_and_corrupt_preferences_are_never_overwritten() {
        let temp = Temp::new();
        let path = temp.pref();
        let mut a = Preference::load(path.clone()).unwrap();
        let mut b = Preference::load(path.clone()).unwrap();
        a.set(true).unwrap();
        assert!(b.set(true).is_err());
        assert!(!b.enabled());
        assert_eq!(fs::read(&path).unwrap(), PREF_ON);
        fs::write(&path, b"unknown version").unwrap();
        assert!(a.set(false).is_err());
        assert!(a.enabled());
        assert!(Preference::load(path.clone()).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"unknown version");
        fs::write(&path, [0u8; 65]).unwrap();
        assert!(Preference::load(path).is_err());
    }

    #[test]
    fn unchanged_preference_does_not_write_or_acknowledge_stale_state() {
        let temp = Temp::new();
        let path = temp.pref();
        let mut cached = Preference::load(path.clone()).unwrap();
        let mut writer = Preference::load(path.clone()).unwrap();
        cached.set(false).unwrap();
        assert!(!path.exists());
        writer.set(true).unwrap();
        assert!(cached.set(false).is_err());
        assert!(!cached.enabled());
        assert_eq!(fs::read(&path).unwrap(), PREF_ON);
        writer.set(true).unwrap();
        assert_eq!(fs::read(&path).unwrap(), PREF_ON);
    }

    #[test]
    fn concurrent_writer_does_not_block_or_mutate_preference() {
        let temp = Temp::new();
        let path = temp.pref();
        let mut pref = Preference::load(path.clone()).unwrap();
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path.with_extension("v1.lock"))
            .unwrap();
        lock.try_lock().unwrap();
        assert!(pref.set(true).is_err());
        assert!(!pref.enabled());
        assert!(!path.exists());
        drop(lock);
        pref.set(true).unwrap();
    }
}
