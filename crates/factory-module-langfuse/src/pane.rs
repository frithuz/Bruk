//! Connections are configured here. Bruk owns both independent grants.
use super::s3::Bucket;
use super::*;
use factory_module_api::{
    services::HttpError,
    settings::{
        Field, FieldCondition, FieldKind, FieldProblem, InfoRow, Notice, NoticeTone, SelectChoice,
        SettingAction, SettingActionOutcome, SettingsSchema, SettingsSection,
    },
};
use serde_json::json;
use std::sync::Mutex;

#[derive(Default)]
pub(super) struct Pane {
    checked: Mutex<Option<Connection>>,
    bucket_checked: Mutex<Option<Bucket>>,
}

impl ModuleSettingsHandler for Pane {
    fn settings_schema(&self, ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        let region = FieldKind::choice([
            SelectChoice::new("eu", "Europe"),
            SelectChoice::new("us", "United States"),
            SelectChoice::new("jp", "Japan"),
            SelectChoice::new("hipaa", "HIPAA"),
            SelectChoice::new("custom", "Self-hosted"),
        ]);
        let mut destination = SettingsSection::new("destination", "Langfuse project")
            .with_item(Field::new("region", "Data region", region).with_default(json!("eu")))
            .with_item(
                Field::new("origin", "Base URL", FieldKind::text())
                    .with_description("Include any base path. Use HTTPS or a local loopback address such as http://127.0.0.1:3000.")
                    .with_visible_when(FieldCondition::equals("region", "custom")),
            )
            .with_item(
                Field::new("project", "Project ID", FieldKind::text())
                    .with_description("Copy the ID from Langfuse project settings."),
            )
            .with_item(
                Field::new("environment", "Environment", FieldKind::text())
                    .with_default(json!("default")),
            )
            .with_item(
                Field::new("api_key", "Secret key", FieldKind::secret_picker())
                    .with_description("Choose a dedicated API key credential from Settings › Secrets. Clear this selection to disconnect the key."),
            )
            .with_item(
                SettingAction::new("test", "Test Connection")
                    .with_description("Reads the list of accessible projects using the saved key. No trace or prompt is sent."),
            );
        if let Some(saved) = Connection::saved(ctx)?
            && self
                .checked
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                == Some(&saved)
        {
            destination = destination.with_item(InfoRow::new(
                "verified",
                "Last connection test",
                "Project access verified",
            ));
        }
        let access = Notice::new(
            "scope",
            NoticeTone::Info,
            "Approve this destination in Settings › Telemetry › OpenTelemetry",
            "Limit workflows, chat, tool activity, native spans and optional content there. \
             Shared capture settings remain the upper limit. This permission covers traces only. \
             Antigravity native spans are unavailable. Transcript access requires separate permission. \
             Check delivery health in OpenTelemetry settings or turn off this module to stop delivery.",
        );
        Ok(SettingsSchema::new()
            .with_section(destination)
            .with_section(SettingsSection::new("access", "Trace access").with_item(access))
            .with_section(self.s3_section(ctx)?))
    }

    fn validate_settings(
        &self,
        _: &ModuleContext,
        settings: &SettingsMap,
    ) -> Result<Vec<FieldProblem>, ModuleError> {
        Ok([
            Connection::parse(settings).err(),
            Bucket::parse(settings).err(),
        ]
        .into_iter()
        .flatten()
        .map(|(field, message)| FieldProblem::new(field, message))
        .collect())
    }

    fn invoke_setting_action(
        &self,
        ctx: &ModuleContext,
        action: &str,
        settings: &SettingsMap,
    ) -> Result<SettingActionOutcome, ModuleError> {
        if action == "test_s3" {
            self.bucket_checked
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            let bucket = Bucket::parse(settings)
                .map_err(|(_, message)| ModuleError::invalid_input(message))?
                .filter(|b| Bucket::saved(ctx).ok().flatten().as_ref() == Some(b))
                .ok_or_else(|| {
                    ModuleError::invalid_input(
                        "Save an S3 endpoint, bucket, region and credential before testing.",
                    )
                })?;
            bucket.test(ctx)?;
            self.bucket_checked
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .replace(bucket);
            return Ok(SettingActionOutcome::RefreshSchema);
        }
        if action != "test" {
            return Err(ModuleError::unsupported("Unknown connection action."));
        }
        self.checked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let connection = Connection::parse(settings)
            .map_err(|(_, message)| ModuleError::invalid_input(message))?;
        if Connection::saved(ctx)?.as_ref() != Some(&connection) {
            return Err(ModuleError::invalid_input(
                "Select a key and save the Langfuse project before testing.",
            ));
        }
        let request = connection.authorize(
            ctx,
            HttpRequest::get(format!("{}/api/public/projects", connection.origin)),
        )?;
        let reply = ctx.http().send(request, &CancelToken::new());
        check(reply, &connection.project)?;
        self.checked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(connection);
        Ok(SettingActionOutcome::RefreshSchema)
    }
}

impl Pane {
    fn s3_section(&self, ctx: &ModuleContext) -> Result<SettingsSection, ModuleError> {
        let mut section = SettingsSection::new("s3", "S3 artifact publishing")
            .with_item(
                Field::new("s3_enabled", "Enable S3 publishing", FieldKind::Bool)
                    .with_default(false)
                    .with_description("No Langfuse project required. Choose a project under Artifact access to approve inventory and any file contents separately."),
            )
            .with_item(
                Field::new("s3_endpoint", "S3 endpoint", FieldKind::text())
                    .with_description("Enter the HTTPS service URL without a bucket. Use path-style S3. Local tests can use http://127.0.0.1 with a port."),
            )
            .with_item(Field::new("s3_bucket", "Bucket", FieldKind::text()))
            .with_item(
                Field::new("s3_region", "Signing region", FieldKind::text())
                    .with_default(json!("us-east-1")),
            )
            .with_item(
                Field::new("s3_prefix", "Key prefix", FieldKind::text())
                    .with_description("Optional. Use a dedicated folder such as team/reviews. The endpoint, bucket, region and prefix are public settings."),
            )
            .with_item(
                Field::new("s3_credential", "S3 credential", FieldKind::secret_picker())
                    .with_description("Choose a dedicated API key credential saved as ACCESS_KEY_ID:SECRET_ACCESS_KEY in Settings › Secrets."),
            )
            .with_item(
                SettingAction::new("test_s3", "Test bucket connection")
                    .with_description("Writes and reads a fixed connection.txt marker under this prefix. The marker stays in the bucket. No artifacts or traces are sent."),
            );
        if let Some(bucket) = Bucket::saved(ctx)? {
            let destination = bucket.destination();
            section = section.with_item(InfoRow::new(
                "s3_target",
                "S3 destination",
                destination.label,
            ));
            if self
                .bucket_checked
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                == Some(&bucket)
            {
                section = section.with_item(InfoRow::new(
                    "s3_verified",
                    "Last bucket test",
                    "Bucket access verified",
                ));
            }
        }
        Ok(section)
    }
}

fn check(response: Result<HttpResponse, HttpError>, project: &str) -> Result<(), ModuleError> {
    const ENDPOINT: &str = "Check the Langfuse base URL and the public projects endpoint.";
    const PROJECT: &str =
        "The selected key cannot access this project. Check the project ID and region.";
    let reply = response.map_err(|err| match err {
        HttpError::Denied { .. } => {
            ModuleError::denied("Allow network access for the Langfuse module.")
        }
        HttpError::Network { .. } | HttpError::TimedOut { .. } => {
            ModuleError::other("Cannot reach Langfuse. Check the network and TLS certificate.")
        }
        _ => ModuleError::invalid_input(ENDPOINT),
    })?;
    match reply.status {
        200 => {
            let body: Value = serde_json::from_slice(&reply.body)
                .map_err(|_| ModuleError::invalid_input(ENDPOINT))?;
            let projects = body["data"]
                .as_array()
                .ok_or_else(|| ModuleError::invalid_input(ENDPOINT))?;
            if projects.iter().any(|p| p["id"] == project) {
                Ok(())
            } else {
                Err(ModuleError::invalid_input(PROJECT))
            }
        }
        401 => Err(ModuleError::invalid_input(
            "Langfuse rejected the secret key. Check the selected key and data region.",
        )),
        403 => Err(ModuleError::denied(PROJECT)),
        _ => Err(ModuleError::invalid_input(ENDPOINT)),
    }
}

#[test]
fn connection_errors_are_distinguishable_and_exclude_response_text() {
    let messages = [
        Err(HttpError::Denied {
            reason: "private".into(),
        }),
        Err(HttpError::Network {
            url: "private".into(),
            message: "private".into(),
        }),
        Ok(HttpResponse::new(401, "", "private")),
        Ok(HttpResponse::new(404, "", "private")),
        Ok(HttpResponse::new(200, "", r#"{"data":[{"id":"private"}]}"#)),
    ]
    .map(|result| check(result, "expected").unwrap_err().to_string());
    assert!(messages.iter().all(|s| !s.contains("private")));
    assert_eq!(
        messages
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        5
    );
}
