//! Where the daemon keeps its files.

use std::{
    fs, io,
    io::Write as _,
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
};

use librespot_core::authentication::Credentials;

#[derive(Clone, Debug)]
pub struct Paths {
    pub state: PathBuf,
    pub cache: PathBuf,
    /// Soloist's own directory, where its API key is.
    pub soloist: PathBuf,
}

impl Paths {
    pub fn from_env() -> io::Result<Self> {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let base = |variable: &str, fallback: &str| {
            std::env::var_os(variable)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .or_else(|| home.as_ref().map(|home| home.join(fallback)))
                .ok_or_else(|| io::Error::other("HOME is not set"))
        };
        let paths = Self {
            state: base("XDG_STATE_HOME", ".local/state")?.join("jukebox"),
            cache: base("XDG_CACHE_HOME", ".cache")?.join("jukebox"),
            soloist: base("XDG_DATA_HOME", ".local/share")?.join("soloist"),
        };
        for dir in [&paths.state, &paths.cache, &paths.covers(), &paths.soloist] {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)?;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        Ok(paths)
    }

    pub fn covers(&self) -> PathBuf {
        self.cache.join("covers")
    }

    fn credentials_file(&self) -> PathBuf {
        self.state.join("credentials.json")
    }

    fn signed_in_file(&self) -> PathBuf {
        self.state.join("signed-in")
    }

    /// Whether Soloist had a sign-in when it last ran.
    pub fn signed_in(&self) -> bool {
        self.signed_in_file().exists()
    }

    pub fn set_signed_in(&self, signed_in: bool) {
        if signed_in == self.signed_in() {
            return;
        }
        let file = self.signed_in_file();
        let done = if signed_in {
            replace(&file, b"")
        } else {
            fs::remove_file(&file)
        };
        if let Err(error) = done {
            log::warn!("{}: {error}", file.display());
        }
    }

    pub fn has_credentials(&self) -> bool {
        self.credentials_file().exists()
    }

    pub fn load_credentials(&self) -> Option<Credentials> {
        let text = fs::read(self.credentials_file()).ok()?;
        match serde_json::from_slice(&text) {
            Ok(credentials) => Some(credentials),
            Err(error) => {
                log::warn!("stored sign-in is unreadable: {error}");
                None
            }
        }
    }

    pub fn save_credentials(&self, credentials: &Credentials) -> io::Result<()> {
        let text = serde_json::to_vec(credentials)?;
        replace(&self.credentials_file(), &text)
    }

    pub fn forget_credentials(&self) {
        match fs::remove_file(self.credentials_file()) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                log::warn!("the sign-in could not be removed: {error}");
            }
            _ => {}
        }
    }
}

/// Replaces a file whole, readable by its owner only.
pub fn replace(path: &Path, contents: &[u8]) -> io::Result<()> {
    let temporary = path.with_extension("new");
    let _ = fs::remove_file(&temporary);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    file.write_all(contents)?;
    file.sync_all()?;
    fs::rename(temporary, path)
}

/// Removes the oldest files of `dir` beyond the newest `keep`.
pub fn prune(dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<_> = entries
        .flatten()
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, path) in files.into_iter().skip(keep) {
        let _ = fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_are_private_and_survive_a_round_trip() {
        let dir = std::env::temp_dir().join(format!("jukebox-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let paths = Paths {
            state: dir.clone(),
            cache: dir.clone(),
            soloist: dir.clone(),
        };
        let credentials = Credentials::with_password("name", "secret");
        paths.save_credentials(&credentials).unwrap();
        paths.save_credentials(&credentials).unwrap();
        assert_eq!(paths.load_credentials(), Some(credentials));
        let mode = fs::metadata(paths.credentials_file())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        paths.forget_credentials();
        assert_eq!(paths.load_credentials(), None);
        fs::remove_dir_all(dir).unwrap();
    }
}
