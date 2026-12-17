//! A mutation is reserved and committed in separate SQLite transactions.
//! Never keep a database guard across a module call. A crash between the two
//! commits leaves a receipt to check, never a request to replay.
use super::{ProjectDatabase, StorageError, TwoStoreSecrets, current_unix_seconds};
use factory_module_api::secret_provider::*;
use factory_secrets::{
    CancellationToken, Destination, PendingOutcome, PendingSecret, SecretBinding, SecretOrigin,
    SecretRecord, SecretResolver, SecretState, Selection, keychain_account_key,
    keychain_item_label, new_secret_id, provider_context, validate_secret_value,
};
use secrecy::{ExposeSecret, SecretString};

type Result<T> = std::result::Result<T, StorageError>;

fn error(message: impl ToString) -> StorageError {
    StorageError::Secret(message.to_string())
}
fn stale() -> StorageError {
    error("The secret changed. Reopen it and check the destination and recipients.")
}

fn profile(db: &ProjectDatabase, resolver: &SecretResolver) -> Result<String> {
    let profile = db.ensure_db_instance_id()?;
    if profile != resolver.snapshot().db_instance_id || db.check_database_path_change()?.is_some() {
        return Err(stale());
    }
    Ok(profile)
}

/// Publish the changed records under the same lock that orders local commits.
/// Preserve project variables and exclusions from the active snapshot.
fn change<D: TwoStoreSecrets + ?Sized, T>(
    db: &D,
    resolver: &SecretResolver,
    f: impl FnOnce(&ProjectDatabase, &str) -> Result<T>,
) -> Result<T> {
    db.sqlite_step(|db| {
        let (answer, records) = db.in_transaction(|| {
            let profile = profile(db, resolver)?;
            let answer = f(db, &profile)?;
            Ok((answer, db.list_secrets()?))
        })?;
        let mut snap = (*resolver.snapshot()).clone();
        snap.records = records;
        resolver.update_snapshot(snap);
        Ok(answer)
    })
}

fn current(db: &ProjectDatabase, shown: &SecretRecord) -> Result<SecretRecord> {
    let row = db.get_secret(&shown.id)?.ok_or_else(stale)?;
    if row.revision != shown.revision
        || row.binding != shown.binding
        || row.kind != shown.kind
        || row.name != shown.name
        || row.pending != shown.pending
    {
        return Err(stale());
    }
    Ok(row)
}

fn binding(
    module: &str,
    store: &Store,
    item: &Candidate,
    origin: SecretOrigin,
) -> Result<SecretBinding> {
    item.validate(store.supports(Operation::Delete))
        .map_err(error)?;
    Ok(SecretBinding {
        module: module.into(),
        store: store.id.clone(),
        store_label: store.label.clone(),
        item_id: item.item_id.clone(),
        reference: item.reference.clone(),
        origin,
        item_label: match &item.field {
            Some(field) => {
                let label = format!("{} · {field}", item.label);
                label[..label.floor_char_boundary(512)].into()
            }
            None => item.label.clone(),
        },
    })
}

fn save(db: &ProjectDatabase, mut record: SecretRecord, new: bool) -> Result<SecretRecord> {
    record.revision += 1;
    if let Some(p) = &mut record.pending {
        p.revision = record.revision
    }
    record.updated_at = current_unix_seconds();
    if new {
        db.insert_secret_row(&record)?;
    } else {
        db.update_secret_row(&record)?;
    }
    Ok(record)
}

pub(super) fn link<D: TwoStoreSecrets + ?Sized>(
    db: &D,
    resolver: &SecretResolver,
    mut record: SecretRecord,
    selection: &Selection,
    existing: bool,
) -> Result<SecretRecord> {
    let dest = selection.destination();
    resolver.validate_selection(selection).map_err(error)?;
    let (_, live) = resolver
        .authorized_provider(
            &dest.module,
            &dest.store.id,
            Operation::Find,
            &provider_context(&CancellationToken::new()),
        )
        .map_err(error)?;
    let selected = binding(
        &dest.module,
        &live,
        selection.candidate(),
        SecretOrigin::Linked,
    )?;
    change(db, resolver, |db, _| {
        resolver.validate_selection(selection).map_err(error)?;
        if existing {
            let prior = current(db, &record)?;
            let manual = prior
                .pending
                .as_ref()
                .is_some_and(|p| p.outcome == PendingOutcome::Unknown);
            if prior.binding.is_keychain()
                || (!manual && prior.binding.origin != SecretOrigin::Linked)
            {
                return Err(stale());
            }
            let expires = record.expires_on;
            record = prior;
            record.expires_on = expires;
        }
        if db.list_secrets()?.iter().any(|r| {
            r.id != record.id
                && r.binding.same_item(&selected)
                && r.pending
                    .as_ref()
                    .is_some_and(|p| p.outcome != PendingOutcome::Failed)
        }) {
            return Err(error(
                "An operation on this item is still unconfirmed. Inspect it first.",
            ));
        }
        record.binding = selected;
        record.pending = None;
        record.state = SecretState::Ready;
        save(db, record, !existing)
    })
}

pub(super) fn create<D: TwoStoreSecrets + ?Sized>(
    db: &D,
    resolver: &SecretResolver,
    mut record: SecretRecord,
    dest: &Destination,
    value: &SecretString,
    project_name: Option<&str>,
) -> Result<SecretRecord> {
    // A pending creation has no usable item reference. Its placeholder is a
    // fresh client key and is never read or accepted for remote deletion.
    let label = keychain_item_label(&record, project_name);
    record.binding = SecretBinding {
        module: dest.module.clone(),
        store: dest.store.id.clone(),
        store_label: dest.store.label.clone(),
        item_label: label,
        item_id: None,
        reference: record.id.clone(),
        origin: SecretOrigin::Managed,
    };
    if record.binding.is_keychain() {
        if dest.store.id != factory_secrets::KEYCHAIN_STORE {
            return Err(stale());
        }
        record.binding.item_id = Some(record.id.clone())
    }
    record.state = SecretState::NeedsValue;
    mutate(db, resolver, &record, Write::Create { value, new: true })?.ok_or_else(stale)
}

pub(super) fn replace<D: TwoStoreSecrets + ?Sized>(
    db: &D,
    resolver: &SecretResolver,
    shown: &SecretRecord,
    value: &SecretString,
    affected: &[SecretRecord],
) -> Result<SecretRecord> {
    let write = if shown
        .pending
        .as_ref()
        .is_some_and(|p| p.kind == MutationKind::Create && p.outcome == PendingOutcome::Failed)
    {
        Write::Create { value, new: false }
    } else {
        Write::Replace { value, affected }
    };
    mutate(db, resolver, shown, write)?.ok_or_else(stale)
}

pub(super) fn delete<D: TwoStoreSecrets + ?Sized>(
    db: &D,
    resolver: &SecretResolver,
    confirmed: &SecretRecord,
) -> Result<()> {
    if confirmed.binding.is_keychain() || confirmed.binding.item_id.is_none() {
        return Err(stale());
    }
    mutate(db, resolver, confirmed, Write::Delete).map(|_| ())
}

#[derive(Clone, Copy)]
enum Write<'a> {
    Create {
        value: &'a SecretString,
        new: bool,
    },
    Replace {
        value: &'a SecretString,
        affected: &'a [SecretRecord],
    },
    Delete,
}

impl Write<'_> {
    fn kind(self) -> (MutationKind, Operation) {
        match self {
            Self::Create { .. } => (MutationKind::Create, Operation::Create),
            Self::Replace { .. } => (MutationKind::Replace, Operation::Replace),
            Self::Delete => (MutationKind::Delete, Operation::Delete),
        }
    }

    fn check(self, db: &ProjectDatabase, row: &SecretRecord) -> Result<()> {
        if row.binding.origin != SecretOrigin::Managed
            || row
                .pending
                .as_ref()
                .is_some_and(|p| p.outcome != PendingOutcome::Failed || p.kind != self.kind().0)
        {
            return Err(error("Only a confirmed managed item can be changed."));
        }
        if matches!(self, Self::Create { .. }) {
            return Ok(());
        }
        let mut others = db.list_secrets()?.into_iter().filter(|other| {
            other.id != row.id
                && (other.binding.same_item(&row.binding)
                    || matches!(self, Self::Delete)
                        && other.binding.module == row.binding.module
                        && other.binding.store == row.binding.store
                        && other.binding.item_id.is_none())
        });
        match self {
            Self::Replace { affected, .. } => {
                let ids = others
                    .map(|r| (r.id, r.revision))
                    .collect::<std::collections::BTreeSet<_>>();
                if ids
                    != affected
                        .iter()
                        .map(|r| (r.id.clone(), r.revision))
                        .collect()
                {
                    return Err(error(
                        "Other secrets using this item changed. Review them before replacing the value.",
                    ));
                }
            }
            Self::Delete if row.binding.item_id.is_none() || others.next().is_some() => {
                return Err(error(
                    "Another binding may use this item. Remove from Bruk instead.",
                ));
            }
            _ => {}
        }
        Ok(())
    }

    fn dispatch(
        self,
        p: &dyn SecretProvider,
        ctx: &ProviderContext,
        row: &SecretRecord,
    ) -> std::result::Result<MutationStatus, ProviderError> {
        let b = &row.binding;
        let pending = row.pending.as_ref().ok_or(ProviderError::Invalid)?;
        let operation_id = pending.operation_id.clone();
        match self {
            Self::Create { value, .. } => {
                let req = CreateRequest {
                    operation_id,
                    item_key: pending.item_key.clone(),
                    label: b.item_label.clone(),
                    value: value.expose_secret().into(),
                };
                req.validate()?;
                p.create(ctx, &b.store, &req).map(MutationStatus::Created)
            }
            Self::Replace { value, .. } => {
                let req = ReplaceRequest {
                    operation_id,
                    reference: b.reference.clone(),
                    value: value.expose_secret().into(),
                };
                req.validate()?;
                p.replace(ctx, &b.store, &req)
                    .map(|()| MutationStatus::Succeeded)
            }
            Self::Delete => {
                let req = DeleteRequest {
                    operation_id,
                    item_id: b.item_id.clone().ok_or(ProviderError::Invalid)?,
                };
                req.validate()?;
                p.delete(ctx, &b.store, &req)
                    .map(|()| MutationStatus::Succeeded)
            }
        }
    }
}

fn mutate<D: TwoStoreSecrets + ?Sized>(
    db: &D,
    resolver: &SecretResolver,
    shown: &SecretRecord,
    write: Write<'_>,
) -> Result<Option<SecretRecord>> {
    let (kind, op) = write.kind();
    let new = matches!(write, Write::Create { new: true, .. });
    let b = &shown.binding;
    if !new {
        db.sqlite_step(|db| write.check(db, &current(db, shown)?))?;
    }
    if let Write::Create { value, .. } | Write::Replace { value, .. } = write {
        validate_secret_value(value.expose_secret()).map_err(error)?;
        resolver.handled_secrets().add(
            if shown.is_internal() {
                "internal"
            } else {
                &shown.name
            },
            value,
        );
    }
    let ctx = provider_context(&CancellationToken::new());
    let epoch = resolver.provider_generation();
    let (provider, store) = resolver
        .authorized_provider(&b.module, &b.store, op, &ctx)
        .map_err(error)?;
    let operation_id = new_secret_id();
    let _claim = resolver.claim_operation(&operation_id).ok_or_else(stale)?;
    let reserved = change(db, resolver, |db, profile| {
        let mut row = if new {
            shown.clone()
        } else {
            current(db, shown)?
        };
        write.check(db, &row)?;
        if epoch != resolver.provider_generation() {
            return Err(stale());
        }
        let item_key = if kind == MutationKind::Create && !b.is_keychain() {
            new_secret_id()
        } else {
            row.id.clone()
        };
        row.pending = Some(PendingSecret {
            profile: profile.into(),
            operation_id: operation_id.clone(),
            kind,
            item_key,
            revision: row.revision,
            outcome: PendingOutcome::Pending,
        });
        row.expires_on = shown.expires_on;
        save(db, row, new)
    })?;
    let result = if epoch == resolver.provider_generation() && ctx.check().is_ok() {
        write.dispatch(provider.as_ref(), &ctx, &reserved)
    } else {
        Err(ProviderError::Unavailable)
    };
    let result = if ctx.check().is_err() || resolver.provider_generation() != epoch {
        Err(ProviderError::UnknownOutcome)
    } else {
        result
    };
    let status = match &result {
        Ok(status) => status.clone(),
        Err(
            ProviderError::UnknownOutcome
            | ProviderError::Timeout
            | ProviderError::Cancelled
            | ProviderError::Unavailable
            | ProviderError::Invalid,
        ) => MutationStatus::Unknown,
        Err(_) => MutationStatus::Failed,
    };
    let saved = finish(db, resolver, &reserved, &store, status);
    if b.is_keychain() {
        if let Ok(Some(row)) = &saved
            && row.state == SecretState::Ready
        {
            let _ = resolver.store().update_label(
                &keychain_account_key(&resolver.snapshot().db_instance_id, &row.id),
                &row.binding.item_label,
            );
        } else if saved.is_err() && db.sqlite_step(|db| db.get_secret(&shown.id))?.is_none() {
            // A local remove raced the OS write. Never do this for a vault.
            let key = keychain_account_key(&reserved.pending.as_ref().unwrap().profile, &shown.id);
            db.sqlite_step(|db| db.add_tombstone(&shown.id, &key))?;
            super::delete_tombstoned_item(db, resolver.store().as_ref(), &shown.id, &key);
        }
    }
    result.map_err(error)?;
    saved
}

fn finish<D: TwoStoreSecrets + ?Sized>(
    db: &D,
    resolver: &SecretResolver,
    reserved: &SecretRecord,
    store: &Store,
    status: MutationStatus,
) -> Result<Option<SecretRecord>> {
    change(db, resolver, |db, profile| {
        let mut row = current(db, reserved)?;
        let pending = row.pending.as_mut().ok_or_else(stale)?;
        if pending.profile != profile
            || pending.revision != row.revision
            || row.binding.store != store.id
        {
            return Err(stale());
        }
        let request = StatusRequest {
            operation_id: pending.operation_id.clone(),
            kind: pending.kind,
        };
        status
            .validate(&request, store.supports(Operation::Delete))
            .map_err(error)?;
        match status {
            MutationStatus::Created(item) => {
                row.binding = binding(&row.binding.module, store, &item, SecretOrigin::Managed)?;
                row.pending = None;
                row.state = SecretState::Ready;
            }
            MutationStatus::Succeeded if pending.kind == MutationKind::Delete => {
                db.delete_secret_row_only(&row.id)?;
                return Ok(None);
            }
            MutationStatus::Succeeded => {
                row.pending = None;
                row.state = SecretState::Ready;
            }
            MutationStatus::Pending => pending.outcome = PendingOutcome::Pending,
            MutationStatus::Failed => pending.outcome = PendingOutcome::Failed,
            MutationStatus::Unknown => pending.outcome = PendingOutcome::Unknown,
        }
        save(db, row, false).map(Some)
    })
}

pub(super) fn reconcile<D: TwoStoreSecrets + ?Sized>(
    db: &D,
    resolver: &SecretResolver,
) -> Result<()> {
    let rows = db.sqlite_step(|db| {
        profile(db, resolver)?;
        db.list_secrets()
    })?;
    for row in rows {
        let Some(p) = &row.pending else { continue };
        if p.outcome == PendingOutcome::Failed || p.profile != resolver.snapshot().db_instance_id {
            continue;
        }
        let Some(_claim) = resolver.claim_operation(&p.operation_id) else {
            continue;
        };
        // The mutation may have finished between listing rows and claiming it.
        if db.sqlite_step(|db| current(db, &row)).is_err() {
            continue;
        }
        let request = StatusRequest {
            operation_id: p.operation_id.clone(),
            kind: p.kind,
        };
        let ctx = provider_context(&CancellationToken::new());
        let epoch = resolver.provider_generation();
        let b = &row.binding;
        let Ok((provider, store)) =
            resolver.authorized_provider(&b.module, &b.store, Operation::Read, &ctx)
        else {
            continue;
        };
        let status = if store.supports(Operation::Status) {
            match provider.status(&ctx, &b.store, &request) {
                Ok(status) => status,
                Err(ProviderError::Unsupported) => MutationStatus::Unknown,
                Err(_) => continue,
            }
        } else {
            MutationStatus::Unknown
        };
        if ctx.check().is_err()
            || epoch != resolver.provider_generation()
            || status
                .validate(&request, store.supports(Operation::Delete))
                .is_err()
        {
            continue;
        }
        if matches!(
            (&status, p.outcome),
            (MutationStatus::Pending, PendingOutcome::Pending)
                | (MutationStatus::Unknown, PendingOutcome::Unknown)
        ) {
            continue;
        }
        if let Err(e) = finish(db, resolver, &row, &store, status)
            && db.sqlite_step(|db| db.get_secret(&row.id))?.as_ref() == Some(&row)
        {
            return Err(e);
        }
    }
    Ok(())
}

pub(super) fn abandon<D: TwoStoreSecrets + ?Sized>(
    db: &D,
    resolver: &SecretResolver,
    shown: &SecretRecord,
) -> Result<()> {
    change(db, resolver, |db, _| {
        let mut row = current(db, shown)?;
        let intent = row.pending.take().ok_or_else(stale)?;
        if intent.outcome == PendingOutcome::Pending {
            return Err(error("This operation is still in progress."));
        }
        if intent.kind == MutationKind::Create {
            db.delete_secret_row_only(&row.id)?;
        } else {
            save(db, row, false)?;
        }
        Ok(())
    })
}

pub(super) fn remove<D: TwoStoreSecrets + ?Sized>(
    db: &D,
    resolver: &SecretResolver,
    shown: &SecretRecord,
) -> Result<()> {
    let key = change(db, resolver, |db, profile| {
        let row = current(db, shown)?;
        let key = row
            .binding
            .is_keychain()
            .then(|| keychain_account_key(profile, &row.id));
        if let Some(key) = &key {
            db.add_tombstone(&row.id, key)?
        }
        db.delete_secret_row_only(&row.id)?;
        Ok(key)
    })?;
    if key.is_some() {
        let ctx = provider_context(&CancellationToken::new());
        if let Ok((provider, store)) = resolver.authorized_provider(
            &shown.binding.module,
            &shown.binding.store,
            Operation::Delete,
            &ctx,
        ) && provider
            .delete(
                &ctx,
                &store.id,
                &DeleteRequest {
                    operation_id: new_secret_id(),
                    item_id: shown.id.clone(),
                },
            )
            .is_ok()
        {
            db.sqlite_step(|db| db.delete_tombstone(&shown.id))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
