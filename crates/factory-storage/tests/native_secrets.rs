//! Install the public, independently built example into a disposable profile.
//! No real Keychain service, working tree, upstream account or network is used.
#![cfg(unix)]

use factory_module_api::{
    ModuleId,
    secret_provider::{FindRequest, ProviderError},
};
use factory_modules::{ModuleHost, ModuleHostConfig, SqliteSettings};
use factory_secrets::{
    CancellationToken, ChatSecretsCache, CredentialKind, Destination, EnvScope, Exposure,
    InternalPurpose, MemoryStore, PendingOutcome, RunSecretsCache, SecretKind, SecretOrigin,
    SecretRecord, SecretResolver, Sharing,
};
use factory_storage::{ProjectDatabase, TwoStoreSecrets};
use secrecy::{ExposeSecret, SecretString};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, mpsc},
    time::Duration,
};

const MODULE: &str = "acme.vault";
const VALUE: &str = "synthetic-deploy-7Q!Z";
const LOGIN: &str = "private-sign-in-3J!N";

struct Profile {
    modules: PathBuf,
    store: Arc<MemoryStore>,
    path: PathBuf,
}

struct App {
    db: ProjectDatabase,
    host: Arc<ModuleHost>,
    resolver: Arc<SecretResolver>,
}

impl Profile {
    fn start(&self) -> App {
        let db = ProjectDatabase::open(&self.path).unwrap();
        let resolver = Arc::new(SecretResolver::new(
            self.store.clone(),
            db.build_secrets_metadata_snapshot(&Default::default())
                .unwrap(),
        ));
        let config = ModuleHostConfig::new(&self.modules)
            .with_settings(Arc::new(SqliteSettings::open(&self.path).unwrap()))
            .with_handled_secrets(resolver.handled_secrets())
            .with_secret_store(self.store.clone(), db.ensure_db_instance_id().unwrap());
        let host = Arc::new(ModuleHost::start_with_keychain(config, vec![]));
        resolver.set_registry(host.secret_providers());
        App { db, host, resolver }
    }
    fn data(&self, file: &str) -> PathBuf {
        self.modules.join(MODULE).join("data").join(file)
    }
    fn flag(&self, name: &str) {
        fs::write(self.data(name), "").unwrap()
    }
    fn clear(&self, name: &str) {
        fs::remove_file(self.data(name)).unwrap()
    }
    fn count(&self, op: &str) -> usize {
        fs::read_to_string(self.data("calls"))
            .unwrap_or_default()
            .lines()
            .filter(|line| line.split_whitespace().next() == Some(op))
            .count()
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.host.shutdown()
    }
}
impl App {
    fn scan(&self) {
        let (tx, rx) = mpsc::channel();
        self.host.rescan_native(move || {
            let _ = tx.send(());
        });
        for _ in 0..2 {
            rx.recv_timeout(Duration::from_secs(15)).unwrap();
        }
        assert!(self.host.secret_providers().provider(MODULE).is_some());
        self.db.reconcile_operations(&self.resolver).unwrap();
    }
    fn destination(&self, id: &str) -> Destination {
        self.resolver
            .destinations()
            .into_iter()
            .find(|d| d.store.id == id)
            .unwrap()
    }
    fn create(
        &self,
        name: &str,
        store: &str,
    ) -> Result<SecretRecord, factory_storage::StorageError> {
        self.db.create_managed(
            &self.resolver,
            env(name),
            &self.destination(store),
            &SecretString::from(VALUE),
            None,
        )
    }
    fn link(&self, record: SecretRecord, store: &str, reference: &str) -> SecretRecord {
        let page = self
            .resolver
            .find(
                &self.destination(store),
                FindRequest {
                    query: reference.into(),
                    cursor: None,
                    exact: true,
                },
                &CancellationToken::new(),
            )
            .unwrap();
        self.db
            .link_secret(&self.resolver, record, &page.candidates[0])
            .unwrap()
    }
    fn row(&self, name: &str) -> SecretRecord {
        self.db
            .list_secrets()
            .unwrap()
            .into_iter()
            .find(|r| r.name == name)
            .unwrap()
    }
}

fn env(name: &str) -> SecretRecord {
    SecretRecord::new_keychain(
        name,
        SecretKind::Env {
            scope: EnvScope::App {
                shared_with: Sharing::AllProjects,
            },
            exposure: Exposure::AgentAndSteps,
        },
        0,
    )
}

fn clean(path: &Path) {
    let bytes = fs::read(path).unwrap();
    for secret in [VALUE, LOGIN, "7Q!Z", "3J!N"] {
        assert!(
            !bytes.windows(secret.len()).any(|w| w == secret.as_bytes()),
            "private text in {path:?}"
        )
    }
}

#[test]
fn native_and_builtin_with_one_profile_across_disconnects_and_restarts() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let profile = Profile {
        modules: root.join("modules"),
        store: Arc::default(),
        path: root.join("bruk.db"),
    };
    let mut app = profile.start();
    let cancel = CancellationToken::new();
    assert_eq!(app.resolver.destinations().len(), 1);
    let key = app.create("DEPLOY_TOKEN", "local").unwrap();
    let next = app
        .db
        .replace_managed(&app.resolver, &key, &"dev".into(), &[])
        .unwrap();
    assert_eq!(
        app.resolver
            .resolve_picked(&key.id, &cancel)
            .unwrap()
            .unwrap()
            .expose_secret(),
        "dev"
    );
    app.db.remove_local(&app.resolver, &next).unwrap();
    assert!(
        app.resolver
            .resolve_picked(&key.id, &cancel)
            .unwrap()
            .is_none()
    );

    let build = Command::new("python3")
        .arg("-I")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../examples/native-module/package.py"
        ))
        .args(["--example", "vault"])
        .arg(root)
        .env("CARGO_NET_OFFLINE", "true")
        .status()
        .unwrap();
    assert!(build.success());
    let package = root.join("acme.vault.zip");
    let installed = app.host.install_package(&package, &cancel).unwrap();
    assert!(app.host.secret_providers().provider(MODULE).is_none());
    app.host
        .approve_package(&app.host.review_package(installed.id()).unwrap())
        .unwrap();
    app.scan();
    assert_eq!(app.resolver.destinations().len(), 3);
    assert_eq!(profile.count("read"), 0);
    let item = app.link(env("DEPLOY_TOKEN"), "work", "deploy/token");
    let github = app.link(
        SecretRecord::new_keychain(
            "GitHub",
            SecretKind::Internal {
                purpose: InternalPurpose::Credential {
                    credential: CredentialKind::GitHubToken,
                },
            },
            0,
        ),
        "shared",
        "deploy/token",
    );
    assert_eq!(profile.count("read"), 0);
    assert_eq!(profile.count("create"), 0);
    assert_eq!(
        app.resolver
            .resolve_internal(&github.id, &cancel)
            .unwrap()
            .expose_secret(),
        "team"
    );
    let mut run = RunSecretsCache::new();
    let mut chat = ChatSecretsCache::new();
    for expected in ["dev", "new"] {
        for cache in [
            &mut run as &mut dyn factory_secrets::SecretsCache,
            &mut chat,
        ] {
            let output = app.resolver.resolve_for_execution(1, cache, &cancel);
            assert_eq!(output.values.len(), 1);
            assert_eq!(
                output.values["DEPLOY_TOKEN"].value.expose_secret(),
                expected
            );
        }
        profile.flag("rotated");
    }
    // A later transcript can quote both revisions and an earlier Keychain value.
    let redactor = app.resolver.handled_secrets().redactor();
    let mut stream = factory_secrets::StreamingRedactor::new(redactor.clone());
    let mut text = String::new();
    for chunk in [
        "development token=d",
        "ev n",
        "ew key=prefix",
        VALUE,
        "suffix",
    ] {
        text.push_str(&stream.push(chunk));
    }
    text.push_str(&stream.flush());
    assert!(text.starts_with("development token=[secret:"));
    assert_eq!(text.matches("[secret:").count(), 3);
    assert!(!text.contains(VALUE));
    let mut payload = serde_json::json!({"password":"a", "description":"development"});
    redactor.redact_json_value(&mut payload);
    assert_eq!(payload["password"], "[secret:internal]");
    assert_eq!(payload["description"], "development");

    let values = app.host.module_settings(MODULE).unwrap();
    app.host
        .invoke_module_setting_action(MODULE, "logout", &values)
        .unwrap();
    assert_eq!(
        app.destination("work").store.error,
        Some(ProviderError::SignInRequired)
    );
    assert!(app.resolver.resolve_picked(&item.id, &cancel).is_err());
    assert_eq!((profile.count("token"), profile.count("browser")), (0, 0));
    app.host
        .invoke_private_action(
            MODULE,
            app.host.native_revision(MODULE),
            "token",
            &values,
            LOGIN.into(),
        )
        .unwrap();
    app.host
        .invoke_module_setting_action(MODULE, "browser", &values)
        .unwrap();
    assert_eq!(app.host.module_settings(MODULE).unwrap(), values);
    assert_eq!((profile.count("token"), profile.count("browser")), (1, 1));

    profile.flag("pause-read");
    let before = profile.count("read");
    let worker = app.resolver.clone();
    let id = item.id.clone();
    let thread = std::thread::spawn(move || worker.resolve_picked(&id, &CancellationToken::new()));
    let start = std::time::Instant::now();
    while profile.count("read") == before {
        assert!(start.elapsed() < Duration::from_secs(10));
        // The standalone process signals a blocked read through its on-disk counter.
        #[allow(clippy::disallowed_methods)]
        std::thread::sleep(Duration::from_millis(10));
    }
    let id = ModuleId::from_static(MODULE);
    app.host.set_package_enabled(&id, false).unwrap();
    profile.clear("pause-read");
    assert!(thread.join().unwrap().is_err());
    app.db.remove_local(&app.resolver, &item).unwrap();
    app.host.set_package_enabled(&id, true).unwrap();
    app.scan();
    assert_eq!(profile.count("delete"), 0);

    profile.flag("drop-next");
    assert!(app.create("LOST", "work").is_err());
    let intent = app.row("LOST").pending.unwrap();
    assert_eq!(profile.count("create"), 1);
    drop(app);
    profile.flag("pending");
    app = profile.start();
    app.scan();
    assert_eq!(
        app.row("LOST").pending.unwrap().outcome,
        PendingOutcome::Pending
    );
    profile.clear("pending");
    profile.flag("no-find");
    app.db.reconcile_operations(&app.resolver).unwrap();
    let owner = app.row("LOST");
    assert_eq!(owner.binding.origin, SecretOrigin::Managed);
    assert_eq!(owner.binding.item_id.as_ref(), Some(&intent.item_key));
    assert_eq!(profile.count("create"), 1);
    assert_eq!(
        app.resolver
            .resolve_picked(&owner.id, &cancel)
            .unwrap()
            .unwrap()
            .expose_secret(),
        VALUE
    );
    profile.clear("no-find");
    let second = app.link(env("PIN"), "work", &format!("{}/pin", intent.item_key));
    assert!(app.db.delete_remote(&app.resolver, &owner).is_err());
    assert!(
        app.db
            .replace_managed(&app.resolver, &owner, &"new".into(), &[])
            .is_err()
    );
    assert_eq!((profile.count("delete"), profile.count("replace")), (0, 0));
    app.db.remove_local(&app.resolver, &owner).unwrap();
    assert_eq!(app.row("PIN").binding.origin, SecretOrigin::Linked);
    assert_eq!(
        app.resolver
            .resolve_picked(&second.id, &cancel)
            .unwrap()
            .unwrap()
            .expose_secret(),
        "1234"
    );
    let disposable = app.create("DISPOSABLE", "work").unwrap();
    profile.flag("drop-next");
    assert!(
        app.db
            .replace_managed(&app.resolver, &disposable, &"rotated".into(), &[])
            .is_err()
    );
    drop(app);
    app = profile.start();
    app.scan();
    assert_eq!(profile.count("replace"), 1);
    assert!(app.row("DISPOSABLE").pending.is_none());
    profile.flag("drop-next");
    assert!(
        app.db
            .delete_remote(&app.resolver, &app.row("DISPOSABLE"))
            .is_err()
    );
    drop(app);
    app = profile.start();
    app.scan();
    assert!(app.db.get_secret(&disposable.id).unwrap().is_none());
    assert_eq!(profile.count("delete"), 1);
    assert_eq!((profile.count("token"), profile.count("browser")), (1, 1));
    drop(app);
    clean(&profile.path);
    clean(&profile.data("calls"));
    clean(&profile.data("items.json"));
}
