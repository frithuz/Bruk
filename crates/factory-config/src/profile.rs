//! The desktop owns the physical folder, not a checkout, a process name or an SQLite file.
//! A persistent marker protects closed profiles. An OS lock next to the marker protects open
//! ones, including over database replacement. Run workers have independent, narrower leases.

use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Write},
    path::{Component, Path, PathBuf},
    sync::Arc,
};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};

use factory_types::Channel;
use uuid::Uuid;

use crate::{BrukHome, HOME_DATABASE_FILE, HomeEnvironment, HomeError, HomeSetup};

pub const LOCK_FILE: &str = ".bruk-lock";
pub const MARKER_FILE: &str = ".bruk-profile";
const PROFILES: &str = "Profiles";
const SESSIONS: &str = "Sessions";

/// Resolved before the desktop asks for settings, secrets, modules or a restored window.
/// Only Release can be waiting for a folder choice. Its locator survives in this object so
/// reset and setup never have to resolve another environment.
#[derive(Clone, Debug)]
pub struct Launch {
    profile: Option<Profile>,
    environment: Option<HomeEnvironment>,
    suggested_root: Option<PathBuf>,
    isolated: bool,
}

impl Launch {
    pub fn system(channel: Channel, name: Option<&str>) -> Result<Self, HomeError> {
        match channel {
            Channel::Dev => Self::dev(&dev_base()?, name, false),
            Channel::Release if name.is_some() => Err(HomeError::ReleaseProfile),
            Channel::Release => Self::release(HomeEnvironment::system()?, false),
        }
    }

    pub fn isolated_release(environment: HomeEnvironment) -> Result<Self, HomeError> {
        Self::release(environment, true)
    }

    pub fn isolated_dev(base: &Path, name: Option<&str>) -> Result<Self, HomeError> {
        Self::dev(base, name, true)
    }

    fn dev(base: &Path, name: Option<&str>, isolated: bool) -> Result<Self, HomeError> {
        let kind = match name {
            Some(name) => Kind::named(name)?,
            None => Kind::Session(Uuid::new_v4().to_string()),
        };
        let folder = Folder::dev(base, kind)?;
        let profile = folder.acquire(true)?;
        Ok(Self {
            profile: Some(profile),
            environment: None,
            suggested_root: None,
            isolated,
        })
    }

    fn release(environment: HomeEnvironment, isolated: bool) -> Result<Self, HomeError> {
        let folder = Folder::configured(&environment)?;
        let open = environment.env_override.is_some() || folder.has_database()?;
        let mut launch = Self {
            profile: None,
            environment: Some(environment),
            suggested_root: None,
            isolated,
        };
        if open {
            launch.profile = Some(folder.acquire(true)?);
        } else {
            // During another owner's first launch or reset the SQLite file can be absent.
            // Do not mistake that interval for an unconfigured Release installation.
            let root = folder.home.root();
            launch.suggested_root = Some(root.to_owned());
            if folder.file(&root.join(LOCK_FILE))?.is_some() {
                drop(folder.acquire(false)?);
            } else if folder.file(&root.join(MARKER_FILE))?.is_some() {
                folder.check(false)?;
            }
        }
        Ok(launch)
    }

    /// Show the setup preview only for a database that Release could adopt.
    pub fn can_adopt(environment: &HomeEnvironment, input: &str) -> bool {
        environment
            .setup_root(input)
            .and_then(|root| Folder::release(environment, root))
            .and_then(Folder::database_path)
            .is_ok()
    }

    /// Adopt or create the user's choice under the same lock the app keeps after setup.
    pub fn set_up(
        environment: &HomeEnvironment,
        input: &str,
        isolated: bool,
    ) -> Result<(Self, HomeSetup), HomeError> {
        let root = environment.setup_root(input)?;
        let profile = Folder::release(environment, root)?.acquire(true)?;
        let home = profile.home().clone();
        let adopted_existing = home.is_initialized();
        home.ensure_layout()?;
        environment.remember_root(home.root())?;
        Ok((
            Self {
                profile: Some(profile),
                environment: Some(environment.clone()),
                suggested_root: None,
                isolated,
            },
            HomeSetup {
                home,
                adopted_existing,
            },
        ))
    }

    pub fn profile(&self) -> Option<&Profile> {
        self.profile.as_ref()
    }

    pub fn channel(&self) -> Channel {
        self.profile().map_or(Channel::Release, Profile::channel)
    }

    pub fn is_isolated(&self) -> bool {
        self.isolated
    }

    pub fn release_environment(&self) -> Option<&HomeEnvironment> {
        self.environment.as_ref()
    }

    pub fn suggested_root(&self) -> Option<&Path> {
        self.suggested_root.as_deref()
    }

    /// A reset in a user-selected Release folder returns to first-launch setup.
    pub fn after_reset(mut self) -> Self {
        if let Some(env) = &self.environment
            && env.env_override.is_none()
        {
            self.suggested_root = Some(env.default_root.clone());
            self.profile = None;
        }
        self
    }
}

/// Clones share the same lock. There is no path-only constructor, and the last owner closes
/// the descriptor. Rust opens it close-on-exec. In particular it must never be passed to a
/// shell worker alongside that worker's per-attempt lock.
#[derive(Clone, Debug)]
pub struct Profile(Arc<FolderLock>);

#[derive(Debug)]
struct FolderLock {
    folder: Folder,
    lock: File,
}

impl Drop for FolderLock {
    fn drop(&mut self) {
        // A concurrent fork may still have the descriptor briefly, before close-on-exec.
        // Unlock explicitly so the last owner can immediately re-open this folder.
        let _ = self.lock.unlock();
    }
}

impl Profile {
    pub fn home(&self) -> &BrukHome {
        &self.0.folder.home
    }

    pub fn channel(&self) -> Channel {
        self.0.folder.kind.channel()
    }

    pub fn is_fresh(&self) -> bool {
        matches!(self.0.folder.kind, Kind::Session(_))
    }

    pub fn name(&self) -> Option<&str> {
        match &self.0.folder.kind {
            Kind::Release => None,
            Kind::Named(name) | Kind::Session(name) => Some(name),
        }
    }

    /// Re-check the marker, lock identity and managed paths before another open or reset.
    pub fn validate(&self) -> Result<(), HomeError> {
        let folder = &self.0.folder;
        let lock_path = self.home().root().join(LOCK_FILE);
        let on_disk = folder
            .file(&lock_path)?
            .ok_or_else(|| folder.error("Missing profile lock."))?;
        #[cfg(unix)]
        {
            let held = self.0.lock.metadata().map_err(|err| folder.error(err))?;
            if held.dev() != on_disk.dev() || held.ino() != on_disk.ino() {
                return Err(folder.error("The folder changed while in use. Quit and reopen it."));
            }
        }
        #[cfg(not(unix))]
        let _ = (&self.0.lock, on_disk);
        if folder
            .file(&self.home().root().join(MARKER_FILE))?
            .is_none()
        {
            return Err(
                folder.error("The profile marker disappeared. Quit and check the selected folder.")
            );
        }
        folder.check(false)
    }

    /// Abandoned-session cleanup may only inspect an existing, marked, unlocked session.
    pub fn existing_session(base: &Path, id: &str) -> Result<Self, HomeError> {
        Folder::dev(base, Kind::session(id)?)?.acquire(false)
    }
}

#[derive(Clone, Debug)]
enum Kind {
    Release,
    Named(String),
    Session(String),
}

impl Kind {
    fn named(name: &str) -> Result<Self, HomeError> {
        if name.is_empty()
            || name.len() > 120
            || name.trim() != name
            || name.starts_with(['-', '.'])
            || name.ends_with('.')
            || !name
                .chars()
                .all(|ch| ch.is_alphanumeric() || matches!(ch, ' ' | '.' | '-' | '_'))
        {
            return Err(HomeError::InvalidProfileName);
        }
        Ok(Self::Named(name.to_owned()))
    }

    fn session(id: &str) -> Result<Self, HomeError> {
        if !Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id) {
            return Err(HomeError::InvalidProfileName);
        }
        Ok(Self::Session(id.to_owned()))
    }

    fn channel(&self) -> Channel {
        match self {
            Self::Release => Channel::Release,
            _ => Channel::Dev,
        }
    }

    fn marker(&self) -> String {
        match self {
            Self::Release => "release\n".to_owned(),
            Self::Named(name) => format!("dev-profile/{name}\n"),
            Self::Session(id) => format!("dev-session/{id}\n"),
        }
    }
}

pub fn dev_base() -> Result<PathBuf, HomeError> {
    dirs::config_dir()
        .map(|dir| dir.join(Channel::Dev.name()))
        .ok_or(HomeError::ConfigDirUnavailable)
}

/// A candidate only. The database-path tool uses the same checks without becoming an owner.
#[derive(Clone, Debug)]
struct Folder {
    home: BrukHome,
    kind: Kind,
}

impl Folder {
    fn configured(environment: &HomeEnvironment) -> Result<Self, HomeError> {
        let root = match &environment.env_override {
            Some(root) => root.clone(),
            None => environment
                .checked_locator()?
                .unwrap_or_else(|| environment.default_root.clone()),
        };
        Self::release(environment, root)
    }

    fn release(environment: &HomeEnvironment, root: PathBuf) -> Result<Self, HomeError> {
        factory_types::self_host::external("Release profile");
        let folder = Self {
            home: BrukHome::at(root),
            kind: Kind::Release,
        };
        let root = folder.home.root();
        if !root.is_absolute() {
            return Err(HomeError::RelativePath(root.to_owned()));
        }
        // Reserve the entire Dev tree, including the gap between creating a session and
        // marking it. Also check the resolved path for aliases of the tree.
        if let Some(support) = environment.locator_path.parent().and_then(Path::parent) {
            let base = support.join(Channel::Dev.name());
            let actual = physical(root).map_err(|err| folder.error(err))?;
            let dev = physical(&base).map_err(|err| folder.error(err))?;
            if root.starts_with(&base) || actual.starts_with(&dev) || dev.starts_with(&actual) {
                return Err(folder
                    .error("That location belongs to Bruk Dev. Choose a different Bruk folder."));
            }
        }
        folder.check_parents()?;
        Ok(folder)
    }

    fn dev(base: &Path, kind: Kind) -> Result<Self, HomeError> {
        if !base.is_absolute() {
            return Err(HomeError::RelativePath(base.to_owned()));
        }
        let root = match &kind {
            Kind::Named(name) => base.join(PROFILES).join(name),
            Kind::Session(id) => base.join(SESSIONS).join(id),
            Kind::Release => unreachable!(),
        };
        let folder = Self {
            home: BrukHome::at(root),
            kind,
        };
        // Reject links in the Dev base, its group or the profile, including broken links.
        // macOS temp paths (/var, /tmp) and user home directories may themselves be aliases.
        let support = base.ancestors().skip(1).take_while(|p| {
            matches!(
                p.file_name().and_then(|s| s.to_str()),
                Some("Application Support" | "Library")
            )
        });
        // Inspect ancestors before probing a child through a possible symlink.
        let managed: Vec<_> = folder
            .home
            .root()
            .ancestors()
            .take(3)
            .chain(support)
            .collect();
        for dir in managed.into_iter().rev() {
            folder.directory(dir)?;
        }
        folder.check_parents()?;
        Ok(folder)
    }

    fn check_parents(&self) -> Result<(), HomeError> {
        let root = physical(self.home.root()).map_err(|err| self.error(err))?;
        for parent in root.ancestors().skip(1) {
            for name in [MARKER_FILE, HOME_DATABASE_FILE, LOCK_FILE] {
                if self.metadata(&parent.join(name))?.is_some() {
                    return Err(
                        self.error("Bruk folders cannot be nested. Choose a separate folder.")
                    );
                }
            }
        }
        Ok(())
    }

    fn error(&self, reason: impl ToString) -> HomeError {
        let app = self.kind.channel().name();
        HomeError::Profile {
            profile: match &self.kind {
                Kind::Release => app.to_owned(),
                Kind::Named(name) | Kind::Session(name) => format!("{app} ({name})"),
            },
            path: self.home.root().to_owned(),
            reason: reason.to_string(),
        }
    }

    fn metadata(&self, path: &Path) -> Result<Option<Metadata>, HomeError> {
        match path.symlink_metadata() {
            Ok(m) => Ok(Some(m)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(self.error(format!("Cannot inspect '{}': {err}", path.display()))),
        }
    }

    fn file(&self, path: &Path) -> Result<Option<Metadata>, HomeError> {
        let metadata = self.metadata(path)?.filter(|meta| !is_deleted(meta));
        if let Some(meta) = &metadata {
            #[cfg(unix)]
            let linked = meta.nlink() != 1;
            #[cfg(not(unix))]
            let linked = false;
            if !meta.is_file() || linked {
                return Err(self.error(format!(
                    "Expected a regular, unlinked file at '{}'.",
                    path.display()
                )));
            }
        }
        Ok(metadata)
    }

    fn directory(&self, dir: &Path) -> Result<(), HomeError> {
        if self.metadata(dir)?.is_some_and(|meta| !meta.is_dir()) {
            return Err(self.error(format!(
                "Expected a folder, without links, at '{}'.",
                dir.display()
            )));
        }
        Ok(())
    }

    fn has_database(&self) -> Result<bool, HomeError> {
        Ok(self.file(self.home.database_path())?.is_some())
    }

    fn check(&self, claim: bool) -> Result<(), HomeError> {
        let root = self.home.root();
        let marker = root.join(MARKER_FILE);
        let expected = self.kind.marker();
        let marked = self.file(&marker)?;
        if let Some(meta) = &marked {
            if meta.len() != expected.len() as u64
                || fs::read(&marker).map_err(|err| self.error(err))? != expected.as_bytes()
            {
                return Err(self.error("This folder belongs to another channel or profile. Open it with its original app."));
            }
        } else if !matches!(self.kind, Kind::Release) {
            if !claim {
                return Err(self.error("No matching Dev profile marker."));
            }
            for entry in fs::read_dir(root).map_err(|err| self.error(err))? {
                if entry.map_err(|err| self.error(err))?.file_name() != LOCK_FILE {
                    return Err(self.error("Bruk Dev needs an empty folder. Open existing data in Bruk or choose another profile name."));
                }
            }
        }
        self.has_database()?;
        for suffix in ["-wal", "-shm", "-journal"] {
            self.file(&root.join(format!("{HOME_DATABASE_FILE}{suffix}")))?;
        }
        for dir in [
            self.home.projects_dir(),
            self.home.runs_dir(),
            self.home.chats_dir(),
            self.home.modules_dir(),
            root.join(".pasted"),
            root.join(".nsh"),
        ] {
            self.directory(&dir)?;
        }
        if claim && marked.is_none() {
            let mut file = private_file()
                .write(true)
                .create_new(true)
                .open(marker)
                .map_err(|err| self.error(err))?;
            file.write_all(expected.as_bytes())
                .and_then(|_| file.sync_all())
                .map_err(|err| self.error(err))?;
        }
        Ok(())
    }

    fn acquire(self, create: bool) -> Result<Profile, HomeError> {
        let root = self.home.root();
        if create {
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            builder.mode(0o700);
            if matches!(self.kind, Kind::Session(_)) {
                builder
                    .recursive(true)
                    .create(root.parent().unwrap())
                    .map_err(|err| self.error(err))?;
                builder.recursive(false);
            } else {
                builder.recursive(true);
            }
            builder.create(root).map_err(|err| self.error(err))?;
        }
        let path = root.join(LOCK_FILE);
        if self.file(&path)?.is_none()
            && matches!(self.kind, Kind::Named(_))
            && fs::read_dir(root)
                .map_err(|err| self.error(err))?
                .next()
                .is_some()
            && !root
                .join(LOCK_FILE)
                .try_exists()
                .map_err(|err| self.error(err))?
        {
            // Never plant a lock in pre-existing, unowned data. A concurrent first start
            // may already have created one, in which case the nonblocking lock decides.
            return Err(self.error("Choose an empty folder or an existing Bruk Dev profile."));
        }
        let lock = private_file()
            .read(true)
            .write(true)
            .create(create)
            .open(path)
            .map_err(|err| {
                self.error(format!(
                    "Cannot access the folder lock. Check folder permissions and try again ({err})."
                ))
            })?;
        lock.try_lock().map_err(|err| match err {
            fs::TryLockError::WouldBlock => self.error("Another Bruk window owns this folder. Quit the other app or choose a different profile."),
            fs::TryLockError::Error(err) => self.error(format!("Cannot lock this folder. Check folder permissions and try again ({err}).")),
        })?;
        self.check(create)?;
        Ok(Profile(Arc::new(FolderLock { folder: self, lock })))
    }

    fn database_path(self) -> Result<PathBuf, HomeError> {
        self.check(false)?;
        self.file(&self.home.root().join(LOCK_FILE))?;
        if !self.has_database()? {
            return Err(self.error("No database exists in this folder."));
        }
        Ok(self.home.database_path().to_owned())
    }
}

/// Whether a file was deleted while it was looked up: macOS can still find it then, with no links
/// left. SQLite deletes its sidecars whenever the last connection to a database closes, on another
/// thread or in another process.
fn is_deleted(meta: &Metadata) -> bool {
    #[cfg(unix)]
    let deleted = meta.nlink() == 0;
    #[cfg(not(unix))]
    let deleted = {
        let _ = meta;
        false
    };
    deleted
}

fn private_file() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    options
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    options
}

/// Canonicalize the part that exists without creating the missing tail.
fn physical(path: &Path) -> io::Result<PathBuf> {
    if path.components().any(|c| c == Component::ParentDir) {
        return Err(io::Error::other("Use a path without '..'."));
    }
    for ancestor in path.ancestors() {
        match ancestor.canonicalize() {
            Ok(base) => return Ok(base.join(path.strip_prefix(ancestor).unwrap())),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::other("Cannot resolve this folder."))
}

/// Path lookup only. Never creates a profile, locks a running app or opens SQLite.
pub fn existing_release_database() -> Result<PathBuf, HomeError> {
    Folder::configured(&HomeEnvironment::system()?)?.database_path()
}

/// Path lookup only, like [`existing_release_database`], for the folder of installed modules.
/// Never creates the folder. A folder without a database can still hold modules.
pub fn existing_release_modules() -> Result<PathBuf, HomeError> {
    let folder = Folder::configured(&HomeEnvironment::system()?)?;
    folder.check(false)?;
    Ok(folder.home.modules_dir())
}

pub fn existing_dev_database(name: &str, session: bool) -> Result<PathBuf, HomeError> {
    let kind = if session {
        Kind::session(name)?
    } else {
        Kind::named(name)?
    };
    Folder::dev(&dev_base()?, kind)?.database_path()
}

#[cfg(test)]
mod tests;
