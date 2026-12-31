//! The state folder: the host's key, its grants and the models its owner declared.
//!
//! One program at a time works on a state folder: it holds a lock on the `lock` file for as
//! long as it runs. The files are as private as the folder's file permissions make them.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use oml_host::{Model, Saved};
use zeroize::Zeroizing;

pub fn at(path: &Path, e: impl std::fmt::Display) -> String {
    format!("{}: {e}", path.display())
}

/// Opens a new file that only its owner can read (on Unix). It never follows or replaces an
/// existing file.
fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// What a temporary file's name ends with.
const TEMPORARY: &str = ".tmp";

/// Counts this program's temporary files, so that no two share a name.
static WRITES: AtomicU64 = AtomicU64::new(0);

/// Writes a file so that a reader sees the old text or the new, never a part: a private
/// temporary file beside it, under a name no other write uses, then a rename over it. A
/// write that fails leaves the old file as it was and no temporary file behind.
fn write_atomically(path: &Path, text: &str) -> Result<(), String> {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    let nth = WRITES.fetch_add(1, Ordering::Relaxed);
    name.push(format!(".{}.{nth}{TEMPORARY}", std::process::id()));
    let temporary = path.with_file_name(name);
    let written = (|| {
        let mut file = create_private(&temporary).map_err(|e| at(&temporary, e))?;
        file.write_all(text.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|e| at(&temporary, e))?;
        std::fs::rename(&temporary, path).map_err(|e| at(path, e))
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

fn key_from_hex(text: &str) -> Option<Zeroizing<[u8; 32]>> {
    let digits = text.as_bytes();
    if digits.len() != 64 {
        return None;
    }
    let mut key = Zeroizing::new([0u8; 32]);
    for (byte, [high, low]) in key.iter_mut().zip(digits.as_chunks::<2>().0) {
        let high = char::from(*high).to_digit(16)?;
        let low = char::from(*low).to_digit(16)?;
        *byte = u8::try_from(high * 16 + low).ok()?;
    }
    Some(key)
}

fn key_to_hex(key: &[u8; 32]) -> Zeroizing<String> {
    let mut text = Zeroizing::new(String::with_capacity(64));
    for byte in key {
        for nibble in [byte >> 4, byte & 15] {
            text.push(char::from_digit(u32::from(nibble), 16).unwrap_or('0'));
        }
    }
    text
}

/// An open state folder. While this value lives, no other program can open the same folder.
pub struct StateFolder {
    folder: PathBuf,
    /// Holds the lock; the system releases it when the program ends, however it ends.
    _lock: std::fs::File,
}

impl StateFolder {
    /// Opens the folder, making it for its owner only if it is missing. An existing folder
    /// that other users can open is refused, not changed. So is a folder another program has
    /// open.
    pub fn open(folder: &Path) -> Result<Self, String> {
        if folder.is_dir() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(folder)
                    .map_err(|e| at(folder, e))?
                    .permissions()
                    .mode();
                if mode & 0o077 != 0 {
                    let problem = "other users can open this folder; make it private \
                                   (chmod 700) or choose another with --state";
                    return Err(at(folder, problem));
                }
            }
        } else {
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            builder.create(folder).map_err(|e| at(folder, e))?;
        }
        let path = folder.join("lock");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(false);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let lock = options.open(&path).map_err(|e| at(&path, e))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(at(
                    folder,
                    "a host is running on this folder. Type the command into that host, \
                     or stop it first",
                ));
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(at(&path, e)),
        }
        // Temporary files of a run that was stopped half-way. Nobody else writes here: the
        // lock is held.
        for entry in std::fs::read_dir(folder).map_err(|e| at(folder, e))? {
            let entry = entry.map_err(|e| at(folder, e))?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("grants.json.") && name.ends_with(TEMPORARY) {
                std::fs::remove_file(entry.path()).map_err(|e| at(&entry.path(), e))?;
            }
        }
        Ok(Self {
            folder: folder.to_owned(),
            _lock: lock,
        })
    }

    /// Reads the host's key, or makes one on first use.
    pub fn key(&self) -> Result<Zeroizing<[u8; 32]>, String> {
        let path = self.folder.join("key");
        if path.exists() {
            let text = Zeroizing::new(std::fs::read_to_string(&path).map_err(|e| at(&path, e))?);
            return key_from_hex(text.trim()).ok_or_else(|| at(&path, "not a key file"));
        }
        let key = Zeroizing::new(oml_transport::generate_key());
        let mut file = create_private(&path).map_err(|e| at(&path, e))?;
        writeln!(file, "{}", *key_to_hex(&key)).map_err(|e| at(&path, e))?;
        Ok(key)
    }

    /// The grants and ended grants. A missing file is a host that never paired; a file that
    /// can't be read is an error, not an empty host.
    pub fn saved(&self) -> Result<Saved, String> {
        let path = self.folder.join("grants.json");
        match std::fs::read(&path) {
            Ok(text) => serde_json::from_slice(&text).map_err(|e| at(&path, e)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Saved::default()),
            Err(e) => Err(at(&path, e)),
        }
    }

    pub fn save(&self, saved: &Saved) -> Result<(), String> {
        let path = self.folder.join("grants.json");
        let text = serde_json::to_string_pretty(saved).map_err(|e| at(&path, e))?;
        write_atomically(&path, &format!("{text}\n"))
    }

    /// The models the person who runs the host declared, in `models.json`: a JSON array.
    /// Without the file the host has no models, and every capability is approved with none.
    pub fn models(&self) -> Result<Vec<Model>, String> {
        let path = self.folder.join("models.json");
        match std::fs::read(&path) {
            Ok(text) => serde_json::from_slice(&text).map_err(|e| at(&path, e)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(at(&path, e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("oml-ref-host-{name}-{}", std::process::id()))
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn the_folder_and_its_files_are_private_and_the_key_is_kept() {
        let folder = scratch("private");
        let state = StateFolder::open(&folder).unwrap();
        let key = state.key().unwrap();
        assert_eq!(*state.key().unwrap(), *key);
        assert_eq!(*key_from_hex(&key_to_hex(&key)).unwrap(), *key);

        assert_eq!(state.saved().unwrap(), Saved::default());
        let saved = Saved {
            grants: Vec::new(),
            ended: vec![("ab".repeat(32), 5)],
        };
        state.save(&saved).unwrap();
        state.save(&saved).unwrap();
        assert_eq!(state.saved().unwrap(), saved);
        let temporaries = |folder: &Path| {
            std::fs::read_dir(folder)
                .unwrap()
                .filter(|e| {
                    e.as_ref()
                        .unwrap()
                        .file_name()
                        .to_string_lossy()
                        .ends_with(TEMPORARY)
                })
                .count()
        };
        assert_eq!(temporaries(&folder), 0);

        // A save that can't finish is an error, leaves what was saved before as it was, and
        // leaves no temporary file. Here a folder stands where the file should go.
        std::fs::rename(folder.join("grants.json"), folder.join("kept.json")).unwrap();
        std::fs::create_dir(folder.join("grants.json")).unwrap();
        std::fs::write(folder.join("grants.json").join("in-the-way"), "").unwrap();
        assert!(state.save(&saved).is_err());
        assert_eq!(temporaries(&folder), 0);
        std::fs::remove_dir_all(folder.join("grants.json")).unwrap();
        std::fs::rename(folder.join("kept.json"), folder.join("grants.json")).unwrap();

        // A temporary file left by a run that was stopped is cleared when the folder opens.
        std::fs::write(folder.join("grants.json.1.0.tmp"), "half").unwrap();
        drop(state);
        let state = StateFolder::open(&folder).unwrap();
        assert_eq!(temporaries(&folder), 0);
        assert_eq!(state.saved().unwrap(), saved);
        #[cfg(unix)]
        {
            assert_eq!(mode(&folder), 0o700);
            for file in ["key", "grants.json", "lock"] {
                assert_eq!(mode(&folder.join(file)), 0o600, "{file}");
            }
        }

        // A file that can't be read is an error, never an empty host.
        std::fs::write(folder.join("grants.json"), "{").unwrap();
        assert!(state.saved().is_err());
        std::fs::write(folder.join("key"), "not a key").unwrap();
        assert!(state.key().is_err());
        std::fs::write(
            folder.join("models.json"),
            r#"[{"id":"m","type":"chat","extra":1}]"#,
        )
        .unwrap();
        assert!(state.models().is_err());
        std::fs::write(folder.join("models.json"), r#"[{"id":"m","type":"chat"}]"#).unwrap();
        assert_eq!(state.models().unwrap()[0].id, "m");
        drop(state);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn one_program_at_a_time_opens_a_folder() {
        let folder = scratch("lock");
        let first = StateFolder::open(&folder).unwrap();
        let second = StateFolder::open(&folder).err().unwrap();
        assert!(second.contains("a host is running"), "{second}");
        drop(first);
        drop(StateFolder::open(&folder).unwrap());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_others_can_open_is_refused_not_changed() {
        use std::os::unix::fs::PermissionsExt;
        let folder = scratch("open");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            StateFolder::open(&folder)
                .err()
                .unwrap()
                .contains("chmod 700")
        );
        assert_eq!(mode(&folder), 0o755);
        assert!(!folder.join("lock").exists());
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
