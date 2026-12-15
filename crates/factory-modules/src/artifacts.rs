//! Host-initiated, single-version delivery. No workflow subscription and
//! no standing read service. Only the host can issue an approval.
use crate::{
    HostError, ModuleHost,
    host::{ModuleEntry, Shared, guard},
    lock, telemetry,
};
use factory_module_api::{
    CancelRegistration, CancelToken, CapabilityRequest, ModuleError,
    artifact::{
        self, Contribution, Delivery, Destination, Exporter, Manifest, Outcome, Reader, Receipt,
    },
};
use sha2::{Digest, Sha256};
use std::{
    sync::{Arc, Mutex, Weak, mpsc},
    thread,
    time::Duration,
};

mod grants;
mod links;
pub(crate) use grants::Grants;
pub use grants::{Grant, Review, Scope};
pub use links::{ArtifactStep, ConfirmedLink, LinkPlan};

const DEADLINE: Duration = Duration::from_secs(120);

pub(crate) struct Registration {
    handler: Arc<dyn Exporter>,
    retired: CancelToken,
}

impl Registration {
    pub(crate) fn collect(entry: &ModuleEntry) -> Result<Option<Self>, ModuleError> {
        let handler = guard("listing its artifact exporter", || {
            entry.module.artifact_exporter()
        })?;
        if handler.is_some() != entry.manifest.contributions.artifact_exporter.is_some() {
            return Err(ModuleError::InvalidManifest {
                message: "The artifact exporter does not match its declaration.".into(),
            });
        }
        Ok(handler.map(|handler| Self {
            handler,
            retired: CancelToken::new(),
        }))
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.retired.cancel();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    pub module: String,
    pub destination: Destination,
    pub contribution: Contribution,
}

impl Offer {
    /// Match the recipient and immutable version without persisting a URL
    /// or contacting an exporter. A label edit leaves this identity intact.
    pub fn receipt_key(&self, version: &str, sha256: &str) -> String {
        let scope = serde_json::to_vec(&(
            &self.module,
            &self.destination.id,
            &self.destination.endpoint,
            version,
            sha256,
        ))
        .expect("receipt scope consists of strings");
        format!("{:x}", Sha256::digest(scope))
    }
}

/// Host policy only. Neither module settings nor a workflow can grant access.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Access {
    pub inventory: bool,
    pub contents: bool,
    pub format: bool,
    pub executions: bool,
}

/// Bound to one profile, live registration, destination and immutable item.
#[derive(Clone)]
pub struct Approval {
    host: Weak<Shared>,
    offer: Offer,
    delivery: Delivery,
    contents: bool,
    trace_route: Option<(u64, Arc<CancelRegistration>)>,
    retired: CancelToken,
    revoked: CancelToken,
}

impl Approval {
    pub fn revoke(&self) {
        self.revoked.cancel();
    }

    pub fn delivery(&self) -> &Delivery {
        &self.delivery
    }

    pub fn contents(&self) -> bool {
        self.contents
    }

    pub fn receipt_key(&self) -> String {
        let manifest = &self.delivery.manifest;
        self.offer
            .receipt_key(&manifest.version_id, &manifest.sha256)
    }

    /// Check before opening local content. Dispatch also rechecks the live offer.
    pub fn active(&self, host: &ModuleHost) -> bool {
        !self.revoked.is_cancelled()
            && !self.retired.is_cancelled()
            && !host.artifact_delivery_stopped()
            && self.host.ptr_eq(&Arc::downgrade(&host.shared))
            && self.trace_route.as_ref().is_none_or(|(generation, _)| {
                host.telemetry
                    .workflow_trace_route(&self.offer.module)
                    .is_some_and(|(current, _)| current == *generation)
            })
    }
}

fn denied() -> HostError {
    ModuleError::denied("Check the artifact exporter, destination and file approval.").into()
}

impl ModuleHost {
    /// A credential loaded after a transfer can match a previously public ID.
    pub fn redact_archive_status(&self, label: &str) -> String {
        self.shared.redactors.redact(label)
    }

    /// A retiring host may keep unrelated sessions open. Close readers and
    /// prevent new transfers immediately, independently of host shutdown.
    pub fn stop_artifact_delivery(&self) {
        self.artifact_grants.stopped.cancel();
    }

    pub fn artifact_delivery_stopped(&self) -> bool {
        self.artifact_grants.stopped.is_cancelled() || self.quit.is_cancelled()
    }

    pub fn uses_artifact_database(&self, path: &std::path::Path) -> bool {
        !self.artifact_delivery_stopped() && self.shared.settings.uses_database(path)
    }

    pub(crate) fn invalidate_artifact_access(&self, id: &str) {
        if let Ok(entry) = self.entry(id) {
            let retired = lock(&entry.running)
                .as_mut()
                .and_then(|r| r.artifacts.as_mut())
                .map(|a| std::mem::take(&mut a.retired));
            if let Some(token) = retired {
                token.cancel();
            }
        }
    }

    pub fn artifact_offer(&self, id: &str) -> Result<Option<Offer>, HostError> {
        if self.artifact_delivery_stopped() {
            return Err(denied());
        }
        let entry = self.entry(id)?;
        let Some(contribution) = entry.manifest.contributions.artifact_exporter else {
            return Ok(None);
        };
        let Some((handler, retired)) = lock(&entry.running)
            .as_ref()
            .and_then(|r| r.artifacts.as_ref())
            .map(|a| (a.handler.clone(), a.retired.clone()))
        else {
            return Ok(None);
        };
        entry.ctx.check_active()?;
        let ctx = entry.ctx.base.clone();
        let Some(destination) = bounded(
            &[&retired, &self.artifact_grants.stopped, &self.quit],
            Duration::from_secs(5),
            move |_| handler.destination(&ctx),
        )
        .map_err(|_| denied())?
        .map_err(|_| denied())?
        else {
            return Ok(None);
        };
        if !destination.valid()
            || self
                .shared
                .redactors
                .try_redact_value(&destination)
                .as_ref()
                != Some(&destination)
            || destination.endpoint.as_deref().is_some_and(|url| {
                !telemetry::endpoint_host(url)
                    .is_some_and(|host| entry.manifest.grants(CapabilityRequest::Network { host }))
            })
        {
            return Err(denied());
        }
        Ok(Some(Offer {
            module: id.into(),
            destination,
            contribution,
        }))
    }

    /// Apply the exact fields approved by the operator. Unselected metadata
    /// is removed here, before constructing any module request.
    pub fn approve_artifact(
        &self,
        offer: &Offer,
        access: Access,
        delivery_id: String,
        mut manifest: Manifest,
    ) -> Result<Approval, HostError> {
        if !access.inventory || (access.contents && !offer.contribution.contents) {
            return Err(denied());
        }
        if !access.format {
            manifest.media_type = None;
            manifest.schema_version = None;
        }
        if !access.executions {
            manifest.executions.clear();
        }
        let entry = self.entry(&offer.module)?;
        let retired = lock(&entry.running)
            .as_ref()
            .and_then(|r| r.artifacts.as_ref())
            .map(|a| a.retired.clone())
            .ok_or_else(denied)?;
        let revoked = CancelToken::new();
        let trace_route = if manifest.executions.is_empty() {
            None
        } else {
            if !entry
                .manifest
                .contributions
                .exporter
                .is_some_and(|signals| signals.traces)
            {
                return Err(denied());
            }
            let (generation, stop) = self
                .telemetry
                .workflow_trace_route(&offer.module)
                .ok_or_else(denied)?;
            // Only deliveries carrying execution references depend on
            // this trace route. Withdrawal must close active readers too.
            let linked = revoked.clone();
            Some((
                generation,
                Arc::new(stop.on_cancel(move || linked.cancel())),
            ))
        };
        let delivery = Delivery {
            version: artifact::VERSION,
            delivery_id,
            destination: offer.destination.clone(),
            manifest,
        };
        if !delivery.valid()
            || self.artifact_offer(&offer.module)?.as_ref() != Some(offer)
            || self.shared.redactors.try_redact_value(&delivery).as_ref() != Some(&delivery)
            || retired.is_cancelled()
        {
            return Err(denied());
        }
        Ok(Approval {
            host: Arc::downgrade(&self.shared),
            offer: offer.clone(),
            delivery,
            contents: access.contents,
            trace_route,
            retired,
            revoked,
        })
    }

    fn artifact_target(
        &self,
        approval: &Approval,
    ) -> Result<(Arc<ModuleEntry>, Arc<dyn Exporter>), HostError> {
        if !approval.active(self)
            || self.artifact_offer(&approval.offer.module)?.as_ref() != Some(&approval.offer)
            || self
                .shared
                .redactors
                .try_redact_value(&approval.delivery)
                .as_ref()
                != Some(&approval.delivery)
        {
            return Err(denied());
        }
        let entry = self.entry(&approval.offer.module)?;
        let handler = lock(&entry.running)
            .as_ref()
            .and_then(|r| r.artifacts.as_ref())
            .map(|a| a.handler.clone())
            .ok_or_else(denied)?;
        if !approval.active(self) {
            return Err(denied());
        }
        Ok((entry, handler))
    }

    /// The caller opens the exact verified profile version, at most one
    /// bounded file. Never pass storage handles into a module.
    pub fn deliver_artifact(
        &self,
        approval: &Approval,
        bytes: Option<Vec<u8>>,
        cancel: &CancelToken,
    ) -> Outcome {
        if cancel.is_cancelled() || approval.revoked.is_cancelled() {
            return Outcome::Cancelled {};
        }
        let manifest = &approval.delivery.manifest;
        if approval.contents != bytes.is_some()
            || bytes.as_ref().is_some_and(|data| {
                data.len() as u64 != manifest.byte_count
                    || format!("{:x}", Sha256::digest(data)) != manifest.sha256
            })
        {
            return Outcome::Rejected {};
        }
        let Ok((entry, handler)) = self.artifact_target(approval) else {
            return Outcome::Rejected {};
        };
        // Resolving the live destination may itself load a credential.
        if bytes
            .as_ref()
            .is_some_and(|data| self.shared.redactors.matches_bytes(data))
        {
            return Outcome::Rejected {};
        }
        if cancel.is_cancelled() || !approval.active(self) {
            return Outcome::Cancelled {};
        }
        let delivery = approval.delivery.clone();
        // Only the waiting host owns the snapshot. A retained reader or a
        // stuck worker cannot keep its bytes alive after the call ends.
        let snapshot = bytes.map(Arc::new);
        let source = snapshot.as_ref().map(Arc::downgrade);
        let result = bounded(
            &[
                cancel,
                &approval.revoked,
                &approval.retired,
                &self.artifact_grants.stopped,
                &self.quit,
            ],
            DEADLINE,
            move |stop| {
                let scope = Arc::new(());
                let reader = source.map(|source| {
                    Arc::new(Stream {
                        scope: Arc::downgrade(&scope),
                        source,
                        position: Mutex::new(0),
                        stop: stop.clone(),
                    }) as Arc<dyn Reader>
                });
                if stop.is_cancelled() || entry.ctx.check_active().is_err() {
                    return Outcome::Cancelled {};
                }
                delivery.with_export_context(&entry.ctx, stop, |ctx| {
                    handler.export(ctx, &delivery, reader, stop)
                })
            },
        );
        drop(snapshot);
        let outcome = match result {
            Ok(outcome) => outcome,
            Err(ModuleError::Cancelled) => return Outcome::Cancelled {},
            Err(_) => return Outcome::Unknown {},
        };
        if cancel.is_cancelled() || !approval.active(self) {
            return Outcome::Cancelled {};
        }
        if let Outcome::Confirmed {
            receipt: Some(receipt),
        } = outcome
        {
            if !approval.contents || !self.clean_receipt(&receipt) {
                return Outcome::Unknown {};
            }
            if self
                .shared
                .settings
                .save_artifact_receipt(
                    &approval.receipt_key(),
                    &approval.delivery.delivery_id,
                    &receipt.0,
                )
                .is_err()
            {
                return Outcome::Unknown {};
            }
            // Receipt contents travel only through the originating handler.
            return Outcome::Confirmed { receipt: None };
        }
        outcome
    }

    fn clean_receipt(&self, receipt: &Receipt) -> bool {
        receipt.valid() && self.shared.redactors.redact(&receipt.0) == receipt.0
    }

    /// Recover the acknowledgement without exposing the receipt or calling
    /// the exporter. This also works before a native package has started.
    pub fn confirmed_artifact_delivery(&self, key: &str) -> Result<Option<String>, HostError> {
        let Some((id, value)) = self.shared.settings.artifact_receipt(key)? else {
            return Ok(None);
        };
        if !artifact::valid_uuid(&id) || !self.clean_receipt(&Receipt(value)) {
            return Err(denied());
        }
        Ok(Some(id))
    }

    /// Replay only a confirmed content receipt to its original module.
    /// A fresh approval may narrow the manifest after a restart.
    pub fn restore_artifact_receipt(&self, approval: &Approval) -> Result<bool, HostError> {
        if !approval.contents {
            return Err(denied());
        }
        let (entry, handler) = self.artifact_target(approval)?;
        let Some((id, raw)) = self
            .shared
            .settings
            .artifact_receipt(&approval.receipt_key())?
        else {
            return Ok(false);
        };
        let receipt = Receipt(raw);
        if !self.clean_receipt(&receipt) || !artifact::valid_uuid(&id) || !approval.active(self) {
            return Err(denied());
        }
        let mut delivery = approval.delivery.clone();
        delivery.delivery_id = id;
        bounded(
            &[
                &approval.revoked,
                &approval.retired,
                &self.artifact_grants.stopped,
                &self.quit,
            ],
            Duration::from_secs(5),
            move |stop| {
                delivery.with_export_context(&entry.ctx, stop, |ctx| {
                    handler.restore(ctx, &delivery, &receipt)
                })
            },
        )
        .map_err(|_| denied())?
        .map_err(|_| denied())?;
        Ok(true)
    }
}

struct Stream {
    // Ends on handler return, even before its acknowledgement reaches the host.
    scope: Weak<()>,
    source: Weak<Vec<u8>>,
    position: Mutex<usize>,
    stop: CancelToken,
}

impl Reader for Stream {
    fn next_chunk(&self) -> Result<Vec<u8>, ModuleError> {
        let mut position = lock(&self.position);
        let bytes = self.source.upgrade().ok_or(ModuleError::Cancelled)?;
        if self.scope.strong_count() == 0 || self.stop.is_cancelled() {
            return Err(ModuleError::Cancelled);
        }
        let end = (*position + artifact::CHUNK_BYTES).min(bytes.len());
        let chunk = bytes[*position..end].to_vec();
        *position = end;
        if self.scope.strong_count() == 0 || self.stop.is_cancelled() {
            return Err(ModuleError::Cancelled);
        }
        Ok(chunk)
    }
}

/// Never hold the registry lock while calling a module. In-process handlers
/// have the same cooperative cancellation and deadline as native peers.
fn bounded<T: Send + 'static>(
    parents: &[&CancelToken],
    timeout: Duration,
    run: impl FnOnce(&CancelToken) -> T + Send + 'static,
) -> Result<T, ModuleError> {
    let stop = CancelToken::new();
    let (tx, rx) = mpsc::channel();
    let _hooks = parents
        .iter()
        .map(|token| {
            let stop = stop.clone();
            let tx = tx.clone();
            token.on_cancel(move || {
                let _ = tx.send(Err(ModuleError::Cancelled));
                stop.cancel();
            })
        })
        .collect::<Vec<_>>();
    let worker = stop.clone();
    thread::Builder::new()
        .name("artifact delivery".into())
        .spawn(move || {
            if !worker.is_cancelled() {
                let result = guard("handling artifact delivery", || run(&worker));
                let _ = tx.send(result);
            }
        })
        .map_err(|_| ModuleError::Interrupted)?;
    let result = rx
        .recv_timeout(timeout)
        .unwrap_or(Err(ModuleError::Interrupted));
    if result.is_err() {
        stop.cancel();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_module_api::{Capability, Module, ModuleContext, ModuleId, ModuleManifest};
    use uuid::Uuid;

    struct Archive(&'static str, bool);
    impl Module for Archive {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::new(ModuleId::from_static(self.0), "Test", "1")
                .with_capability(Capability::ArtifactExport)
                .with_artifact_exporter(Contribution {
                    version: 1,
                    contents: self.1,
                })
        }

        fn artifact_exporter(&self) -> Option<Arc<dyn Exporter>> {
            if self.0 == "test.missing" {
                return None;
            }
            Some(Arc::new(Self(self.0, self.1)))
        }
    }

    impl Exporter for Archive {
        fn destination(&self, _: &ModuleContext) -> Result<Option<Destination>, ModuleError> {
            Ok(Some(Destination {
                id: "example".into(),
                label: "Example".into(),
                endpoint: (self.0 == "test.unauthorized").then(|| "https://example.test".into()),
            }))
        }

        fn export(
            &self,
            _: &ModuleContext,
            _: &Delivery,
            _: Option<Arc<dyn Reader>>,
            _: &CancelToken,
        ) -> Outcome {
            Outcome::Confirmed {
                receipt: Some(Receipt("test-object".into())),
            }
        }
    }

    #[test]
    fn reject_missing_handlers_network_permission_and_cross_recipient_receipts() {
        let root = tempfile::tempdir().unwrap();
        let modules = [
            "test.first",
            "test.second",
            "test.inventory",
            "test.missing",
            "test.unauthorized",
        ];
        let host = ModuleHost::start(
            crate::ModuleHostConfig::new(root.path()),
            modules
                .iter()
                .map(|id| Arc::new(Archive(id, *id != "test.inventory")) as Arc<dyn Module>)
                .collect(),
        );
        for id in modules {
            assert_eq!(
                host.set_module_enabled(id, true).is_ok(),
                id != "test.missing"
            );
        }
        assert!(host.artifact_offer("test.unauthorized").is_err());
        let mut item = Manifest {
            version_id: Uuid::new_v4().to_string(),
            byte_count: 0,
            sha256: format!("{:x}", Sha256::digest([])),
            media_type: None,
            schema_version: None,
            executions: vec![],
        };
        let approve = |name, item: &Manifest| {
            host.approve_artifact(
                &host.artifact_offer(name).unwrap().unwrap(),
                Access {
                    inventory: true,
                    contents: true,
                    ..Access::default()
                },
                Uuid::new_v4().to_string(),
                item.clone(),
            )
        };
        assert!(approve("test.inventory", &item).is_err());
        let first = approve("test.first", &item).unwrap();
        let other = approve("test.second", &item).unwrap();
        assert_eq!(
            host.deliver_artifact(&first, Some(vec![]), &CancelToken::new()),
            Outcome::Confirmed { receipt: None }
        );
        assert!(host.restore_artifact_receipt(&first).unwrap());
        assert!(!host.restore_artifact_receipt(&other).unwrap());
        item.sha256 = format!("{:x}", Sha256::digest([1]));
        assert!(
            !host
                .restore_artifact_receipt(&approve("test.first", &item).unwrap())
                .unwrap()
        );
        assert!(host.exporter_offer("test.first").unwrap().is_none());
        assert!(!host.telemetry.enabled());
    }

    #[test]
    fn deadline_stops_a_stalled_reader_without_accepting_a_late_confirmation() {
        let (send, events) = mpsc::channel();
        let source = Arc::new(vec![1; artifact::CHUNK_BYTES + 1]);
        let weak = Arc::downgrade(&source);
        let result = bounded(&[], Duration::from_millis(100), move |stop| {
            let scope = Arc::new(());
            let stream = Stream {
                scope: Arc::downgrade(&scope),
                source: weak,
                position: Mutex::new(0),
                stop: stop.clone(),
            };
            let _ = stop.wait_timeout(Duration::from_secs(5));
            send.send(stream.next_chunk().is_err()).unwrap();
        });
        assert_eq!(result, Err(ModuleError::Interrupted));
        assert!(events.recv_timeout(Duration::from_secs(5)).unwrap());
    }
}
