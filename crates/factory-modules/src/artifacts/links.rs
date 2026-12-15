//! Resolve a module's own receipts off the workflow thread. The private
//! correlation never becomes a field in a trace, log or module request.
use super::{Approval, Grant, Grants};
use crate::{ModuleHost, lock};
use factory_module_api::{
    CancelRegistration, CancelToken,
    artifact::{Execution, Receipt, valid_uuid},
    exporter::{Ack, ArtifactLink},
};

#[derive(Clone)]
pub struct ArtifactStep {
    pub project: u64,
    pub run: String,
    pub attempt: String,
}

impl std::fmt::Debug for ArtifactStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ArtifactStep(..)")
    }
}

/// The store can queue a reference for the owning exporter but cannot read
/// the receipt or keep its authorization after revocation.
pub struct ConfirmedLink {
    pub(crate) link: ArtifactLink,
    grant: Grant,
    _revoke: CancelRegistration,
    _stop: CancelRegistration,
}

#[derive(Default)]
pub struct LinkPlan {
    pub ready: Vec<ConfirmedLink>,
    /// Record pending associations only after a positive trace acknowledgement.
    pub delivered: Option<Box<dyn FnOnce() + Send>>,
}

pub(super) type Resolver = dyn Fn(&Grant, &ArtifactStep, u64) -> LinkPlan + Send + Sync;

impl Grants {
    pub(crate) fn link_grant(&self, project: u64, module: &str, route: &str) -> Option<Grant> {
        if self.stopped.is_cancelled() || self.resolver.get().is_none() {
            return None;
        }
        let live = lock(&self.live);
        let (grant, _) = live.get(&(project, module.to_owned()))?;
        grant.permits_links(route).then(|| grant.clone())
    }

    pub(crate) fn resolve(&self, grant: &Grant, step: &ArtifactStep, end_ns: u64) -> LinkPlan {
        self.resolver
            .get()
            .map_or_else(LinkPlan::default, |resolve| resolve(grant, step, end_ns))
    }
}

impl ModuleHost {
    pub fn resolve_artifact_links_with(
        &self,
        resolver: impl Fn(&Grant, &ArtifactStep, u64) -> LinkPlan + Send + Sync + 'static,
    ) {
        let _ = self.artifact_grants.resolver.set(Box::new(resolver));
    }

    /// Use the approved manifest, never the path or the local file reader.
    pub fn artifact_link(
        &self,
        grant: &Grant,
        approval: &Approval,
        execution: Execution,
        end_ns: u64,
    ) -> Option<ConfirmedLink> {
        let route = self.telemetry.workflow_trace_binding(grant.module())?;
        if !grant.permits_links(&route) || !approval.contents() || !approval.active(self) {
            return None;
        }
        let (id, value) = self
            .shared
            .settings
            .artifact_receipt(&approval.receipt_key())
            .ok()??;
        let receipt = Receipt(value);
        if !valid_uuid(&id) || !self.clean_receipt(&receipt) {
            return None;
        }
        let mut delivery = approval.delivery().clone();
        delivery.delivery_id = id;
        // Only this execution is needed for linking. No execution list
        // needs to be published in the separate archive manifest.
        delivery.manifest.executions.clear();
        let revoke = self.bind_artifact_approval(grant, approval).ok()?;
        let revoked = approval.revoked.clone();
        let stop = self
            .artifact_grants
            .stopped
            .on_cancel(move || revoked.cancel());
        Some(ConfirmedLink {
            link: ArtifactLink {
                delivery,
                receipt,
                execution,
                end_ns,
                revoked: approval.revoked.clone(),
            },
            grant: grant.clone(),
            _revoke: revoke,
            _stop: stop,
        })
    }

    /// The caller reserves the immutable association before the send.
    /// Do not retry an ambiguous acknowledgement on restart.
    pub fn attach_artifact_link(&self, confirmed: &ConfirmedLink, claim: impl FnOnce() -> bool) {
        let grant = &confirmed.grant;
        let link = &confirmed.link;
        let id = grant.module();
        let Some(destination) = self.telemetry.artifact_link_target(id) else {
            return;
        };
        let Some((generation, stop)) = self.telemetry.workflow_trace_route(id) else {
            return;
        };
        let Ok(entry) = self.entry(id) else { return };
        let Some(handler) = lock(&entry.running)
            .as_ref()
            .and_then(|r| r.exporter.clone())
        else {
            return;
        };
        let Ok(Some(sender)) =
            crate::host::guard("checking artifact links", || handler.artifact_links())
        else {
            return;
        };
        let active = || {
            !stop.is_cancelled()
                && !link.revoked.is_cancelled()
                && self
                    .telemetry
                    .workflow_trace_route(id)
                    .is_some_and(|(g, _)| g == generation)
                && self
                    .telemetry
                    .workflow_trace_binding(id)
                    .is_some_and(|r| grant.permits_links(&r))
                && self
                    .granted_artifact_offer(grant)
                    .is_ok_and(|offer| offer.destination == link.delivery.destination)
                && self
                    .exporter_offer(id)
                    .ok()
                    .flatten()
                    .is_some_and(|offer| offer.destination == destination)
        };
        if !active() || !claim() {
            return;
        }
        let cancel = CancelToken::new();
        let on_cancel = |source: &CancelToken| {
            let cancel = cancel.clone();
            source.on_cancel(move || cancel.cancel())
        };
        let _guards = [
            on_cancel(&stop),
            on_cancel(&link.revoked),
            on_cancel(&self.artifact_grants.stopped),
        ];
        for attempt in 0..=3 {
            if cancel.is_cancelled() || !active() {
                return;
            }
            let result = crate::host::guard("attaching a confirmed artifact", || {
                sender.attach(
                    &entry.ctx,
                    &destination,
                    self.telemetry.resource(),
                    link,
                    &cancel,
                )
            });
            let Ok(Ack::Retry { after_ms }) = result else {
                return;
            };
            let delay = after_ms.unwrap_or(0).max(100 << attempt);
            if attempt == 3
                || delay > 10_000
                || cancel.wait_timeout(std::time::Duration::from_millis(delay))
            {
                return;
            }
        }
    }
}
