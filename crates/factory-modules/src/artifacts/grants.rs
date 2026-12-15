//! Host policy. The module supplies a destination, never the access decision.
//! A new decision has a new identity even if the switches look identical.
use super::{Access, Approval, Offer, denied};
use crate::{HostError, ModuleHost, SettingsBackend, lock};
use factory_module_api::{
    CancelRegistration, CancelToken, ModuleId, artifact::valid_uuid, services::StorageError,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Mutex};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    pub text: bool,
    pub json: bool,
    pub other: bool,
    pub automatic: bool,
    pub format: bool,
    pub executions: bool,
    pub contents: bool,
    // Keep the serialization and binding of existing approvals unchanged.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub links: bool,
}

impl Scope {
    pub fn includes(self, media: &str) -> bool {
        let media = media.to_ascii_lowercase();
        if media == "application/json" || media.ends_with("+json") {
            self.json
        } else if media.starts_with("text/") {
            self.text
        } else {
            self.other
        }
    }

    pub fn access(self) -> Access {
        Access {
            inventory: self.text || self.json || self.other,
            contents: self.contents,
            format: self.format,
            executions: self.executions,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    project: u64,
    module: String,
    revision: String,
    scope: Scope,
    binding: String,
    // Older approvals only kept the binding. An active offer fills the
    // public ID at dispatch in that case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    destination: Option<String>,
    // Pausing trace delivery must not pause independent file publishing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    link_binding: Option<String>,
}

impl Grant {
    pub(super) fn permits_links(&self, route: &str) -> bool {
        self.scope.links && self.scope.contents && self.link_binding.as_deref() == Some(route)
    }

    /// Opaque, profile-specific commitment to this exact recipient and scope.
    pub fn binding(&self) -> &str {
        &self.binding
    }

    pub fn destination(&self) -> Option<&str> {
        self.destination.as_deref()
    }

    pub fn revision(&self) -> &str {
        &self.revision
    }

    pub fn project(&self) -> u64 {
        self.project
    }

    pub fn module(&self) -> &str {
        &self.module
    }

    pub fn scope(&self) -> Scope {
        self.scope
    }
}

type Key = (u64, String);

pub(crate) struct Grants {
    // No module calls or SQLite under this lock. The capture hook only
    // reads this snapshot. Workers check persistent state and the live offer.
    pub(super) live: Mutex<BTreeMap<Key, (Grant, CancelToken)>>,
    pub(super) resolver: std::sync::OnceLock<Box<super::links::Resolver>>,
    changes: Mutex<()>,
    pub(super) stopped: CancelToken,
}

fn load(
    settings: &dyn SettingsBackend,
    project: Option<u64>,
) -> Result<BTreeMap<Key, Grant>, HostError> {
    Ok(settings
        .artifact_grants(project)?
        .into_iter()
        .filter_map(|(project, module, value)| {
            let grant: Grant = serde_json::from_str(&value).ok()?;
            (grant.project == project
                && grant.module == module
                && valid_uuid(&grant.revision)
                && grant.scope.access().inventory
                && serde_json::to_string(&grant).ok()? == value)
                .then_some(((project, module), grant))
        })
        .collect())
}

impl Grants {
    pub(crate) fn new(settings: &dyn SettingsBackend) -> Self {
        let live = load(settings, None)
            .unwrap_or_default()
            .into_iter()
            .map(|(key, grant)| (key, (grant, CancelToken::new())))
            .collect();
        Self {
            live: Mutex::new(live),
            resolver: Default::default(),
            changes: Mutex::default(),
            stopped: CancelToken::new(),
        }
    }
}

/// Snapshot for one project's Settings review. An obsolete grant may still
/// be removed when a destination is disconnected or the module is off.
#[derive(Clone)]
pub struct Review {
    pub offer: Option<Offer>,
    pub approved: Option<Grant>,
    pub can_correlate: bool,
    pub link_target: Option<factory_module_api::exporter::Destination>,
    pub links_active: bool,
    pub project: u64,
    pub module: String,
    profile: String,
    previous: Option<String>,
    trace: Option<String>,
    registration: Option<CancelToken>,
}

impl Review {
    pub fn has_grant(&self) -> bool {
        self.previous.is_some()
    }

    /// A paused link does not withdraw the underlying file approval.
    pub fn active_scope(&self) -> Option<Scope> {
        let mut scope = self.approved.as_ref()?.scope();
        scope.links &= self.links_active;
        Some(scope)
    }
}

impl ModuleHost {
    /// Withdrawal has already closed the registration. Serialize removal of
    /// its saved permissions with any last approval from the old settings page.
    pub(crate) fn forget_package_state(&self, id: &ModuleId) -> Result<(), StorageError> {
        let _change = lock(&self.artifact_grants.changes);
        self.shared.settings.save_external_state(id, None)?;
        lock(&self.artifact_grants.live).retain(|(_, module), _| module != id.as_str());
        Ok(())
    }

    // Never call the module from the capture hook. A retired registration
    // also invalidates an open settings page, even after a quick re-enable.
    fn artifact_registration(&self, module: &str) -> Option<CancelToken> {
        let entry = self.entry(module).ok()?;
        let running = lock(&entry.running);
        Some(running.as_ref()?.artifacts.as_ref()?.retired.clone())
    }

    fn artifact_profile(&self) -> String {
        self.telemetry
            .opaque("artifact.profile", &self.shared.secret_namespace)
    }

    fn artifact_binding(&self, grant: &Grant, offer: &Offer) -> Result<String, HostError> {
        if grant
            .destination()
            .is_some_and(|id| id != offer.destination.id)
        {
            return Err(denied());
        }
        let entry = self.entry(&grant.module)?;
        // An archive containing execution IDs requires live trace access.
        // For links alone freeze the reviewed recipient and check it only
        // when sending the reference, so publishing stays independent.
        let trace = if grant.scope.executions {
            let route = self
                .telemetry
                .workflow_trace_binding(&grant.module)
                .ok_or_else(denied)?;
            if grant.scope.links && !grant.permits_links(&route) {
                return Err(denied());
            }
            Some(route)
        } else {
            grant.link_binding.clone()
        };
        let binding = serde_json::to_string(&(
            self.artifact_profile(),
            grant.project,
            &grant.module,
            &grant.revision,
            grant.scope,
            &offer.destination,
            offer.contribution,
            trace,
            entry.ctx.disconnected().is_some(),
            &entry.manifest.capabilities,
        ))
        .map_err(|_| denied())?;
        Ok(self.telemetry.opaque("artifact.grant.v1", &binding))
    }

    fn saved_artifact_grant(&self, key: &Key) -> Result<Option<Grant>, HostError> {
        Ok(load(self.shared.settings.as_ref(), Some(key.0))?.remove(key))
    }

    pub fn review_artifacts(&self, project: u64, module: &str) -> Result<Review, HostError> {
        let key = (project, module.to_owned());
        let previous = self.saved_artifact_grant(&key)?;
        let registration = self.artifact_registration(module);
        let offer = self.artifact_offer(module).ok().flatten().filter(|_| {
            registration
                .as_ref()
                .is_some_and(|token| !token.is_cancelled())
        });
        let trace = self.telemetry.workflow_trace_binding(module);
        let link_target = self.telemetry.artifact_link_target(module);
        let revision = previous.as_ref().map(|g| g.revision.clone());
        let approved = previous.filter(|g| {
            offer.as_ref().is_some_and(|o| {
                self.artifact_binding(g, o)
                    .is_ok_and(|binding| g.binding == binding)
            })
        });
        let links_active = link_target.is_some()
            && approved
                .as_ref()
                .is_some_and(|g| trace.as_deref().is_some_and(|route| g.permits_links(route)));
        Ok(Review {
            link_target,
            links_active,
            previous: revision,
            approved,
            offer,
            can_correlate: trace.is_some(),
            trace,
            registration,
            project,
            module: module.to_owned(),
            profile: self.artifact_profile(),
        })
    }

    /// Explicit operator action. A revoke needs no working exporter or
    /// network. A replacement cannot inherit deliveries from its predecessor.
    pub fn set_artifact_access(
        &self,
        review: &Review,
        scope: Option<Scope>,
    ) -> Result<(), HostError> {
        let key = (review.project, review.module.clone());
        if review.profile != self.artifact_profile() || self.artifact_delivery_stopped() {
            return Err(denied());
        }
        let grant = if let Some(scope) = scope {
            let offer = review.offer.as_ref().ok_or_else(denied)?;
            if !scope.access().inventory
                || (scope.contents && !offer.contribution.contents)
                || self.artifact_offer(&review.module)?.as_ref() != Some(offer)
                || (scope.links
                    && (!scope.contents
                        || review.link_target.is_none()
                        || self.telemetry.artifact_link_target(&review.module)
                            != review.link_target))
                || ((scope.executions || scope.links)
                    && self.telemetry.workflow_trace_binding(&review.module) != review.trace)
            {
                return Err(denied());
            }
            let mut grant = Grant {
                project: key.0,
                module: key.1.clone(),
                revision: Uuid::new_v4().to_string(),
                scope,
                binding: String::new(),
                destination: Some(offer.destination.id.clone()),
                link_binding: if scope.links {
                    Some(review.trace.clone().ok_or_else(denied)?)
                } else {
                    None
                },
            };
            grant.binding = self.artifact_binding(&grant, offer)?;
            Some(grant)
        } else {
            None
        };
        let value = grant
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| denied())?;
        let old = {
            let _change = lock(&self.artifact_grants.changes);
            if self.saved_artifact_grant(&key)?.map(|g| g.revision) != review.previous
                || (grant.is_some()
                    && review
                        .registration
                        .as_ref()
                        .is_none_or(CancelToken::is_cancelled))
            {
                return Err(denied());
            }
            self.shared
                .settings
                .save_artifact_grant(key.0, &key.1, value.as_deref())?;
            let mut live = lock(&self.artifact_grants.live);
            let old = live.remove(&key);
            if let Some(grant) = grant {
                live.insert(key, (grant, CancelToken::new()));
            }
            old
        };
        if let Some((_, token)) = old {
            token.cancel();
        }
        Ok(())
    }

    /// At startup external packages register after the built-in modules.
    pub fn artifact_exporter_ready(&self, module: &str) -> bool {
        self.artifact_registration(module)
            .is_some_and(|token| !token.is_cancelled())
    }

    /// Lookup only. Admission and dispatch must check the saved grant and
    /// live destination before opening the version.
    pub fn artifact_grant(&self, project: u64, module: &str) -> Option<Grant> {
        lock(&self.artifact_grants.live)
            .get(&(project, module.to_owned()))
            .map(|(grant, _)| grant.clone())
    }

    /// The project and its grants have already cascaded out of SQLite.
    /// Close live readers without affecting another project's approvals.
    pub fn forget_artifact_project(&self, project: u64) {
        let retired: Vec<_> = lock(&self.artifact_grants.live)
            .extract_if(.., |(id, _), _| *id == project)
            .collect();
        for (_, (_, token)) in retired {
            token.cancel();
        }
    }

    /// Local notifications only. Capture cannot select a recipient or grant
    /// itself permission. A newly installed module receives no older versions.
    pub fn automatic_artifact_grants(&self, project: u64, media: &str) -> Vec<Grant> {
        if self.artifact_delivery_stopped() {
            return vec![];
        }
        let mut candidates: Vec<_> = lock(&self.artifact_grants.live)
            .values()
            .filter(|(g, _)| g.project == project && g.scope.automatic && g.scope.includes(media))
            .map(|(g, _)| g.clone())
            .collect();
        // Delivery can be backlogged until after a module is switched on
        // again. Do not admit versions captured while access was paused.
        candidates.retain(|g| {
            self.artifact_exporter_ready(&g.module)
                && (!g.scope.executions || self.telemetry.workflow_trace_route(&g.module).is_some())
        });
        candidates
    }

    pub fn granted_artifact_offer(&self, grant: &Grant) -> Result<Offer, HostError> {
        let review = self.review_artifacts(grant.project, &grant.module)?;
        if review.approved.as_ref() != Some(grant) {
            return Err(denied());
        }
        review.offer.ok_or_else(denied)
    }

    /// Close the gap between checking persistent consent and handing a
    /// reader to module code. Keep the returned registration until completion.
    pub fn bind_artifact_approval(
        &self,
        grant: &Grant,
        approval: &Approval,
    ) -> Result<CancelRegistration, HostError> {
        let key = (grant.project, grant.module.clone());
        let token = {
            let live = lock(&self.artifact_grants.live);
            let (current, token) = live.get(&key).ok_or_else(denied)?;
            if grant != current {
                return Err(denied());
            }
            token.clone()
        };
        if self.saved_artifact_grant(&key)?.as_ref() != Some(grant)
            || approval.offer.module != grant.module
            || self.artifact_binding(grant, &approval.offer)? != grant.binding
            || approval.contents != grant.scope.contents
            || (!grant.scope.format
                && (approval.delivery.manifest.media_type.is_some()
                    || approval.delivery.manifest.schema_version.is_some()))
            || (!grant.scope.executions && !approval.delivery.manifest.executions.is_empty())
            || !approval.active(self)
        {
            return Err(denied());
        }
        let approval = approval.clone();
        Ok(token.on_cancel(move || approval.revoke()))
    }
}
