//! Native agent setup. Descriptors are local to the approved connection.
//! Status and settings are dynamic and fetched on the host's worker threads.

use std::{sync::Arc, time::Duration};

use factory_module_api::{
    CancelToken, ModuleContext, ModuleError, ProgressReport, ProgressSink, ProviderLogins,
    agent::{
        AgentDescriptor, AgentError, AgentProvider, AgentSession, AgentSessionCallbacks,
        AgentStatus, AuthEvent, AuthEventSink, AuthStatus, InstallRequest, InstallStatus,
        SessionStartRequest, SignInRequest,
    },
    settings::{SettingActionOutcome, SettingsMap, SettingsSchema},
};
use factory_module_protocol::RpcError;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::{ACTION_TIMEOUT, NativeModule, SHORT_TIMEOUT, module_error, with_callback};

struct Provider {
    native: Arc<NativeModule>,
    descriptor: AgentDescriptor,
}

/// The protocol requires named fields. In particular a positional list of
/// booleans must never be interpreted as login or sandbox guarantees.
pub(super) fn check_shapes(result: &Value, descriptors: &[AgentDescriptor]) -> Result<(), String> {
    for (index, descriptor) in descriptors.iter().enumerate() {
        let raw = &result["agent_providers"][index];
        if !raw.is_object()
            || raw["capabilities"].is_array()
            || raw["capabilities"]["prompt"].is_array()
            || raw["side_effects"].is_array()
            || !named_entries(&raw["caveats"])
            || !named_entries(&raw["account_methods"])
            || raw["side_effects"]["git_exclude_paths"]
                .as_array()
                .is_some_and(|paths| paths.iter().any(Value::is_array))
        {
            return Err(format!(
                "Invalid agent provider `{}` in module.init.",
                descriptor.id
            ));
        }
    }
    Ok(())
}

fn named_entries(list: &Value) -> bool {
    list.as_array()
        .is_none_or(|entries| entries.iter().all(Value::is_object))
}

pub(super) fn prepare(
    native: &Arc<NativeModule>,
    descriptors: &[AgentDescriptor],
) -> Vec<Arc<dyn AgentProvider>> {
    descriptors
        .iter()
        .map(|descriptor| {
            Arc::new(Provider {
                native: native.clone(),
                descriptor: descriptor.clone(),
            }) as Arc<dyn AgentProvider>
        })
        .collect()
}

/// Isolated hosts can inject fakes. Private profiles can use independent
/// logins. Neither may use another application's account, even if a provider
/// only discloses that the login is shared in its response.
fn check_login(
    policy: ProviderLogins,
    machine_wide: bool,
    status: Option<&AuthStatus>,
) -> Result<(), ModuleError> {
    let shared = matches!(
        status,
        Some(
            AuthStatus::SignedIn {
                shared_machine_wide: true,
                ..
            } | AuthStatus::SignedIn {
                linked_login: true,
                ..
            }
        )
    );
    if !policy.allows_shared() && (machine_wide || shared) {
        return Err(ModuleError::denied(
            "This profile cannot use a shared provider login.",
        ));
    }
    Ok(())
}

impl Provider {
    fn request<T: DeserializeOwned>(
        &self,
        ctx: &ModuleContext,
        method: &str,
        mut params: Value,
        timeout: Duration,
    ) -> Result<T, ModuleError> {
        self.native.context.check_active()?;
        params["id"] = json!(self.descriptor.id);
        let cancel = CancelToken::new();
        let _lease = if ctx.account().is_some() && !self.descriptor.account_methods.is_empty() {
            Some(
                self.native
                    .bind_context(ctx, &mut params, &cancel)
                    .map_err(module_error)?,
            )
        } else {
            None
        };
        self.native
            .peer()
            .request(method, params, &cancel, timeout)
            .map_err(module_error)
    }

    fn check_login(&self, status: Option<&AuthStatus>) -> Result<(), ModuleError> {
        check_login(
            self.native.context().host().provider_logins,
            self.descriptor.capabilities.machine_wide_login,
            status,
        )
    }
}

impl AgentProvider for Provider {
    fn descriptor(&self) -> AgentDescriptor {
        self.descriptor.clone()
    }

    fn settings_schema(&self, ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        let reply: Value = self.request(ctx, "agent.settings_schema", json!({}), SHORT_TIMEOUT)?;
        if !reply.is_object() || !named_entries(&reply["sections"]) {
            return Err(module_error(RpcError::protocol()));
        }
        let schema: SettingsSchema =
            serde_json::from_value(reply).map_err(|_| module_error(RpcError::protocol()))?;
        // Session defaults also read this schema directly from the provider.
        schema.validate().map_err(|_| {
            ModuleError::invalid_input("The provider returned an invalid settings page.")
        })?;
        Ok(schema)
    }

    fn invoke_setting_action(
        &self,
        ctx: &ModuleContext,
        action_id: &str,
        values: &SettingsMap,
    ) -> Result<SettingActionOutcome, ModuleError> {
        self.request(
            ctx,
            "agent.invoke_setting_action",
            json!({"action_id":action_id,"values":values}),
            ACTION_TIMEOUT,
        )
    }

    fn status(&self, ctx: &ModuleContext) -> Result<AgentStatus, ModuleError> {
        let reply: Value = self.request(ctx, "agent.status", json!({}), ACTION_TIMEOUT)?;
        if !reply.is_object()
            || !named_entries(&reply["available_models"])
            || !named_entries(&reply["available_efforts"])
            || !named_entries(&reply["auth"]["methods"])
            || !named_entries(&reply["warnings"])
        {
            return Err(module_error(RpcError::protocol()));
        }
        let status: AgentStatus =
            serde_json::from_value(reply).map_err(|_| module_error(RpcError::protocol()))?;
        if status.auth.is_signed_in() {
            self.check_login(Some(&status.auth))?;
        }
        Ok(status)
    }

    fn install_or_update(
        &self,
        _ctx: &ModuleContext,
        request: InstallRequest,
        progress: &dyn ProgressSink,
        cancel: &CancelToken,
    ) -> Result<InstallStatus, ModuleError> {
        self.native.context.check_active()?;
        let peer = self.native.peer();
        with_callback(
            peer,
            "callback.progress",
            cancel,
            |report: ProgressReport| progress.report(report),
            move |handle, stop| {
                peer.request(
                    "agent.install_or_update",
                    json!({"id": self.descriptor.id, "request":request, "progress":handle}),
                    stop,
                    Duration::from_secs(60 * 60),
                )
                .map_err(module_error)
            },
        )
    }

    fn pin_version(
        &self,
        ctx: &ModuleContext,
        version: Option<String>,
    ) -> Result<InstallStatus, ModuleError> {
        if !self.descriptor.capabilities.supports_version_pinning {
            return Err(ModuleError::unsupported("pinning this agent's version"));
        }
        self.request(
            ctx,
            "agent.pin_version",
            json!({"version": version}),
            ACTION_TIMEOUT,
        )
    }

    fn rollback_version(&self, ctx: &ModuleContext) -> Result<InstallStatus, ModuleError> {
        if !self.descriptor.capabilities.supports_rollback {
            return Err(ModuleError::unsupported("rolling this agent back"));
        }
        self.request(ctx, "agent.rollback_version", json!({}), ACTION_TIMEOUT)
    }

    fn sign_in(
        &self,
        ctx: &ModuleContext,
        request: SignInRequest,
        events: &dyn AuthEventSink,
        cancel: &CancelToken,
    ) -> Result<AuthStatus, ModuleError> {
        self.native.context.check_active()?;
        self.check_login(None)?;
        let peer = self.native.peer();
        // The host sign-in clock owns the timeout and cancels the token. Give
        // it time to do so before the transport abandons the request.
        let timeout = request.timeout().saturating_add(SHORT_TIMEOUT);
        let status = with_callback(
            peer,
            "callback.sign_in",
            cancel,
            |event: AuthEvent| events.emit(event),
            move |handle, stop| {
                let mut params =
                    json!({"id": self.descriptor.id, "request": request, "events": handle});
                let _lease = if self.descriptor.account_methods.is_empty() {
                    None
                } else {
                    Some(
                        self.native
                            .bind_context(ctx, &mut params, stop)
                            .map_err(module_error)?,
                    )
                };
                peer.request("agent.sign_in", params, stop, timeout)
                    .map_err(module_error)
            },
        )?;
        self.check_login(Some(&status))?;
        Ok(status)
    }

    fn sign_out(&self, ctx: &ModuleContext) -> Result<AuthStatus, ModuleError> {
        if !self.descriptor.capabilities.supports_sign_out {
            return Err(ModuleError::unsupported("signing out of this agent"));
        }
        self.check_login(None)?;
        let status = self.request(ctx, "agent.sign_out", json!({}), ACTION_TIMEOUT)?;
        self.check_login(Some(&status))?;
        Ok(status)
    }

    fn forget_secrets(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
        // This call only deletes module-owned credentials, even if the agent
        // also uses a shared login. Never turn a removal into a sign-out.
        self.request(ctx, "agent.forget_secrets", json!({}), ACTION_TIMEOUT)
    }

    fn open_session(
        &self,
        ctx: &ModuleContext,
        request: SessionStartRequest,
        callbacks: Arc<dyn AgentSessionCallbacks>,
        cancel: &CancelToken,
    ) -> Result<Arc<dyn AgentSession>, AgentError> {
        self.native.context.check_active()?;
        self.check_login(None)?;
        super::super::sessions::open(
            &self.native,
            &self.descriptor,
            ctx,
            request,
            callbacks,
            cancel,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_module_api::{AgentProviderId, ModuleId, ModuleManifest};
    use factory_module_protocol::Offer;

    #[test]
    fn registration_requires_named_descriptor_and_capability_fields() {
        let id = AgentProviderId::from_static("pilot");
        let manifest = ModuleManifest::new(ModuleId::from_static("acme.pilot"), "Pilot", "1.0.0")
            .with_agent_provider(id.clone());
        let descriptor = json!(AgentDescriptor::new(id, "Pilot", "Pi"));
        let check = |value: Value| {
            let reply = json!({"agent_providers":[value]});
            super::super::checked_registration(&reply, &manifest, &Offer::default())
        };
        assert!(check(descriptor.clone()).is_ok());
        assert!(check(json!(["pilot", "Pilot", "Pi", descriptor["icon"]])).is_err());
        for extra in [
            json!({"capabilities":[true,true]}),
            json!({"capabilities":{"prompt":[true]}}),
            json!({"side_effects":[[]]}),
            json!({"side_effects":{"git_exclude_paths":[["secret-value","reason"]]}}),
            json!({"capabilities":{"machine_wide_login":"secret-value"}}),
        ] {
            let mut invalid = descriptor.clone();
            invalid
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let err = check(invalid).unwrap_err();
            assert!(!err.contains("secret-value"));
        }
    }

    #[test]
    fn isolated_and_private_profiles_reject_declared_and_reported_shared_accounts() {
        let mut linked = AuthStatus::signed_in();
        let AuthStatus::SignedIn { linked_login, .. } = &mut linked else {
            unreachable!()
        };
        *linked_login = true;
        let mut shared = AuthStatus::signed_in();
        let AuthStatus::SignedIn {
            shared_machine_wide,
            ..
        } = &mut shared
        else {
            unreachable!()
        };
        *shared_machine_wide = true;
        for policy in [
            ProviderLogins::Isolated,
            ProviderLogins::Private,
            ProviderLogins::Shared,
        ] {
            assert!(check_login(policy, false, Some(&AuthStatus::signed_in())).is_ok());
            for (machine, result) in [(true, None), (false, Some(&linked)), (false, Some(&shared))]
            {
                assert_eq!(
                    check_login(policy, machine, result).is_ok(),
                    policy.allows_shared()
                );
            }
        }
    }
}
