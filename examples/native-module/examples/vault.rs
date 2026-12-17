//! Synthetic offline provider. See ../vault/README.md for fixture controls.
//! The host's private store stands in for a remote service. The fixture's
//! data directory contains only non-secret item metadata and receipts.
use api::{
    ModuleContext, ModuleError, ModuleSettingsHandler,
    secret::SecretString,
    secret_provider::*,
    settings::{SettingAction, SettingActionOutcome, SettingsMap, SettingsSchema, SettingsSection},
};
use factory_module_sdk::{api, run_with_features};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

fn main() -> Result<(), factory_module_sdk::RpcError> {
    let features = &["secret.provider.v1"];
    run_with_features(Example::default(), features, features)
}

#[derive(Default)]
struct Example(OnceLock<Arc<Vault>>);

impl api::Module for Example {
    fn manifest(&self) -> api::ModuleManifest {
        let package: Value = serde_json::from_str(include_str!("../vault/module.json")).unwrap();
        serde_json::from_value(package["manifest"].clone()).unwrap()
    }

    fn init(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
        let dir = ctx.storage().data_dir()?;
        self.0.get_or_init(|| {
            Arc::new(Vault {
                host: ctx.clone(),
                dir,
                writer: Mutex::new(()),
            })
        });
        Ok(())
    }
    fn secret_provider(&self) -> Option<Arc<dyn SecretProvider>> {
        Some(self.0.get()?.clone())
    }
    fn settings_handler(&self) -> Option<Arc<dyn ModuleSettingsHandler>> {
        Some(self.0.get()?.clone())
    }
}

struct Vault {
    host: ModuleContext,
    dir: PathBuf,
    writer: Mutex<()>,
}

type Reply<T> = Result<T, ProviderError>;

impl Vault {
    fn flag(&self, name: &str) -> bool {
        self.dir.join(name).exists()
    }

    fn count(&self, op: &str, store: &str, id: &str) -> Reply<()> {
        let mut calls = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("calls"))
            .map_err(|_| ProviderError::Unavailable)?;
        calls
            .write_all(format!("{op} {store} {id}\n").as_bytes())
            .map_err(|_| ProviderError::Unavailable)
    }

    fn state(&self) -> Reply<Value> {
        match fs::read(self.dir.join("items.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| ProviderError::Invalid),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Ok(json!({"items":{},"operations":{},"next":1}))
            }
            Err(_) => Err(ProviderError::Unavailable),
        }
    }

    fn problem(&self) -> Option<ProviderError> {
        if self.flag("locked") {
            Some(ProviderError::Locked)
        } else if self.flag("signed-out") {
            Some(ProviderError::SignInRequired)
        } else {
            None
        }
    }

    fn check(&self, ctx: &ProviderContext, store: &str) -> Reply<()> {
        ctx.check()?;
        if !matches!(store, "work" | "shared") {
            return Err(ProviderError::Denied);
        }
        self.problem().map_or(Ok(()), Err)
    }

    fn candidates(&self, store: &str) -> Reply<Vec<Candidate>> {
        let mut rows = Vec::new();
        let mut add = |id: &str, label: &str| {
            rows.push(field(
                id,
                label,
                "token",
                if self.flag("renamed") { "Key" } else { "Token" },
            ));
            rows.push(field(id, label, "pin", "PIN"));
        };
        add("deploy", "Deploy");
        if store == "work" {
            let state = self.state()?;
            for (id, item) in state["items"].as_object().ok_or(ProviderError::Invalid)? {
                add(id, item["label"].as_str().ok_or(ProviderError::Invalid)?);
            }
        }
        Ok(rows)
    }

    fn value(&self, store: &str, reference: &str) -> Reply<SecretString> {
        let (id, field) = reference.split_once('/').ok_or(ProviderError::Missing)?;
        if id == "deploy" {
            return match field {
                "pin" => Ok("1234".into()),
                "token" if self.flag("rotated") => Ok("new".into()),
                "token" if store == "work" => Ok("dev".into()),
                "token" => Ok("team".into()),
                _ => Err(ProviderError::Missing),
            };
        }
        if store != "work" {
            return Err(ProviderError::Missing);
        }
        let state = self.state()?;
        let slot = state["items"][id]["slot"]
            .as_str()
            .ok_or(ProviderError::Missing)?;
        match field {
            "pin" => Ok("1234".into()),
            "token" => self
                .host
                .secrets()
                .get(slot)
                .map_err(|_| ProviderError::Unavailable)?
                .ok_or(ProviderError::Missing),
            _ => Err(ProviderError::Missing),
        }
    }

    fn commit(
        &self,
        ctx: &ProviderContext,
        store: &str,
        kind: MutationKind,
        id: &str,
        change: impl FnOnce(&mut Value) -> Reply<MutationStatus>,
    ) -> Reply<MutationStatus> {
        // Include refused and repeated calls so a replay cannot evade an assertion.
        let op = match kind {
            MutationKind::Create => "create",
            MutationKind::Replace => "replace",
            MutationKind::Delete => "delete",
        };
        self.count(op, store, id)?;
        if store != "work" {
            return Err(ProviderError::Denied);
        }
        let _guard = self.writer.lock().map_err(|_| ProviderError::Unavailable)?;
        self.check(ctx, store)?;
        let mut state = self.state()?;
        if !state["operations"][id].is_null() {
            return Err(ProviderError::UnknownOutcome);
        }
        let outcome = if self.flag("failed") {
            MutationStatus::Failed
        } else {
            change(&mut state)?
        };
        state["operations"][id] = json!({"kind":kind,"outcome":outcome});
        let tmp = self.dir.join("staged.json");
        fs::write(&tmp, state.to_string())
            .and_then(|_| fs::rename(tmp, self.dir.join("items.json")))
            .map_err(|_| ProviderError::UnknownOutcome)?;
        if fs::remove_file(self.dir.join("drop-next")).is_ok() {
            std::process::exit(1);
        }
        if outcome == MutationStatus::Failed {
            return Err(ProviderError::Denied);
        }
        Ok(outcome)
    }
}

fn field(id: &str, label: &str, name: &str, display: &str) -> Candidate {
    Candidate {
        reference: format!("{id}/{name}"),
        item_id: Some(id.into()),
        label: label.into(),
        field: Some(display.into()),
    }
}

impl SecretProvider for Vault {
    fn stores(&self, ctx: &ProviderContext) -> Reply<Vec<Store>> {
        use Operation::*;
        ctx.check()?;
        let mut stores = Vec::new();
        for (id, label) in [("work", "Work"), ("shared", "Shared")] {
            let mut operations = std::collections::BTreeSet::from([Read]);
            if !self.flag("no-find") {
                operations.insert(Find);
            }
            if id == "work" {
                operations.extend([Create, Replace, Delete]);
                if !self.flag("no-status") {
                    operations.insert(Status);
                }
            }
            stores.push(Store {
                id: id.into(),
                label: label.into(),
                search: id == "work" && operations.contains(&Find),
                operations,
                error: self.problem(),
            });
        }
        Ok(stores)
    }

    fn read(
        &self,
        ctx: &ProviderContext,
        store: &str,
        requests: &[ReadRequest],
    ) -> Reply<Vec<ReadResult>> {
        self.check(ctx, store)?;
        let mut rows: Vec<_> = requests
            .iter()
            .rev()
            .map(|r| ReadResult {
                id: r.id.clone(),
                result: self.value(store, &r.reference),
            })
            .collect();
        // Observing this line guarantees that the paused read has captured its values.
        self.count("read", store, "-")?;
        while self.flag("pause-read") {
            ctx.cancel.wait_timeout(Duration::from_millis(10));
            ctx.check()?;
        }
        if self.flag("malformed") {
            rows.pop();
        }
        Ok(rows)
    }

    fn find(&self, ctx: &ProviderContext, store: &str, req: &FindRequest) -> Reply<FindPage> {
        self.check(ctx, store)?;
        if self.flag("no-find") || (!req.exact && store != "work") {
            return Err(ProviderError::Unsupported);
        }
        self.count("find", store, "-")?;
        let start = match &req.cursor {
            Some(cursor) => cursor.parse().map_err(|_| ProviderError::Invalid)?,
            None => 0usize,
        };
        let mut matches = self
            .candidates(store)?
            .into_iter()
            .filter(|c| {
                if req.exact {
                    c.reference == req.query
                        || (req.query == "deploy/key" && c.reference == "deploy/token")
                } else {
                    c.label.to_lowercase().contains(&req.query.to_lowercase())
                }
            })
            .skip(start);
        let candidates = matches.by_ref().take(2).collect();
        let next_cursor = matches.next().map(|_| (start + 2).to_string());
        Ok(FindPage {
            candidates,
            next_cursor,
        })
    }

    fn create(&self, ctx: &ProviderContext, store: &str, req: &CreateRequest) -> Reply<Candidate> {
        let result = self.commit(
            ctx,
            store,
            MutationKind::Create,
            &req.operation_id,
            |state| {
                let id = req.item_key.as_str();
                if id == "deploy" || !state["items"][id].is_null() {
                    return Err(ProviderError::Denied);
                }
                let next = state["next"].as_u64().ok_or(ProviderError::Invalid)?;
                let slot = format!("fixture-{next}");
                self.host
                    .secrets()
                    .set(&slot, "Synthetic vault item", &req.value)
                    .map_err(|_| ProviderError::UnknownOutcome)?;
                state["next"] = json!(next + 1);
                state["items"][id] = json!({"label":req.label,"slot":slot});
                Ok(MutationStatus::Created(field(
                    id, &req.label, "token", "Token",
                )))
            },
        )?;
        match result {
            MutationStatus::Created(item) => Ok(item),
            _ => Err(ProviderError::UnknownOutcome),
        }
    }

    fn replace(&self, ctx: &ProviderContext, store: &str, req: &ReplaceRequest) -> Reply<()> {
        self.commit(
            ctx,
            store,
            MutationKind::Replace,
            &req.operation_id,
            |state| {
                let id = req
                    .reference
                    .strip_suffix("/token")
                    .ok_or(ProviderError::Missing)?;
                let slot = state["items"][id]["slot"]
                    .as_str()
                    .ok_or(ProviderError::Missing)?;
                self.host
                    .secrets()
                    .set(slot, "Synthetic vault item", &req.value)
                    .map_err(|_| ProviderError::UnknownOutcome)?;
                Ok(MutationStatus::Succeeded)
            },
        )
        .map(|_| ())
    }

    fn delete(&self, ctx: &ProviderContext, store: &str, req: &DeleteRequest) -> Reply<()> {
        self.commit(
            ctx,
            store,
            MutationKind::Delete,
            &req.operation_id,
            |state| {
                let slot = state["items"][&req.item_id]["slot"]
                    .as_str()
                    .ok_or(ProviderError::Missing)?;
                self.host
                    .secrets()
                    .delete(slot)
                    .map_err(|_| ProviderError::UnknownOutcome)?;
                state["items"].as_object_mut().unwrap().remove(&req.item_id);
                Ok(MutationStatus::Succeeded)
            },
        )
        .map(|_| ())
    }

    fn status(
        &self,
        ctx: &ProviderContext,
        store: &str,
        req: &StatusRequest,
    ) -> Reply<MutationStatus> {
        self.count("status", store, &req.operation_id)?;
        self.check(ctx, store)?;
        if self.flag("no-status") || store != "work" {
            return Err(ProviderError::Unsupported);
        }
        let state = self.state()?;
        let op = &state["operations"][&req.operation_id];
        if op["kind"] != json!(req.kind) || self.flag("unknown") {
            return Ok(MutationStatus::Unknown);
        }
        if self.flag("pending") {
            return Ok(MutationStatus::Pending);
        }
        serde_json::from_value(op["outcome"].clone()).map_err(|_| ProviderError::Invalid)
    }
}

impl ModuleSettingsHandler for Vault {
    fn settings_schema(&self, _: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        Ok(SettingsSchema::new().with_section(
            SettingsSection::new("account", "Fixture account")
                .with_item(
                    SettingAction::new("token", "Sign in with token")
                        .with_private_input("Synthetic token"),
                )
                .with_item(SettingAction::new("browser", "Simulate browser sign-in"))
                .with_item(SettingAction::new("logout", "Sign out")),
        ))
    }

    fn invoke_private_action(
        &self,
        ctx: &ModuleContext,
        action: &str,
        _: &SettingsMap,
        input: SecretString,
    ) -> Result<SettingActionOutcome, ModuleError> {
        if action != "token" || input.is_empty() {
            return Err(ModuleError::Cancelled);
        }
        self.count("token", "work", "-")
            .map_err(|_| ModuleError::Cancelled)?;
        ctx.secrets()
            .set("fixture-login", "Synthetic vault login", &input)?;
        let _ = fs::remove_file(self.dir.join("signed-out"));
        Ok(SettingActionOutcome::RefreshSchema)
    }

    fn invoke_setting_action(
        &self,
        ctx: &ModuleContext,
        action: &str,
        _: &SettingsMap,
    ) -> Result<SettingActionOutcome, ModuleError> {
        match action {
            "browser" => {
                self.count("browser", "work", "-")
                    .map_err(|_| ModuleError::Cancelled)?;
                ctx.secrets().set(
                    "fixture-login",
                    "Synthetic vault login",
                    &"synthetic-session".into(),
                )?;
                let _ = fs::remove_file(self.dir.join("signed-out"));
            }
            "logout" => {
                ctx.secrets().delete("fixture-login")?;
                fs::write(self.dir.join("signed-out"), "").map_err(|_| ModuleError::Cancelled)?;
            }
            _ => return Err(ModuleError::Cancelled),
        }
        Ok(SettingActionOutcome::RefreshSchema)
    }
}
