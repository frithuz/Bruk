use crate::{text, valid_origin};
use factory_module_api::{
    ModuleContext, ModuleError, artifact::Destination, services::SettingsScope,
    settings::SettingsMap,
};
use sha2::{Digest, Sha256};

#[derive(PartialEq, Eq)]
pub(crate) struct Bucket {
    pub(super) endpoint: String,
    pub(super) name: String,
    pub(super) region: String,
    pub(super) prefix: String,
    pub(super) reference: String,
    pub(crate) enabled: bool,
}

impl Bucket {
    /// Partial settings can be saved while typing, but cannot receive a grant.
    pub(crate) fn parse(
        settings: &SettingsMap,
    ) -> Result<Option<Self>, (&'static str, &'static str)> {
        let endpoint = text(settings, "s3_endpoint").trim_end_matches('/');
        let name = text(settings, "s3_bucket");
        let region = if settings.contains_key("s3_region") {
            text(settings, "s3_region")
        } else {
            "us-east-1"
        };
        let raw_prefix = text(settings, "s3_prefix");
        let prefix = raw_prefix.strip_suffix('/').unwrap_or(raw_prefix);
        let reference = text(settings, "s3_credential");
        if !endpoint.is_empty() && (!valid_origin(endpoint) || endpoint.len() > 1600) {
            return Err((
                "s3_endpoint",
                "Enter an HTTPS service endpoint without credentials, bucket, query or fragment. Only numeric loopback allows HTTP.",
            ));
        }
        let alphanumeric = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
        if !name.is_empty()
            && (!(3..=63).contains(&name.len())
                || !alphanumeric(name.as_bytes()[0])
                || !alphanumeric(name.as_bytes()[name.len() - 1])
                || !name.bytes().all(|b| alphanumeric(b) || b".-".contains(&b))
                || name.contains("..")
                || name.parse::<std::net::Ipv4Addr>().is_ok())
        {
            return Err((
                "s3_bucket",
                "Enter a bucket name of 3 to 63 lowercase letters, numbers, dots or hyphens.",
            ));
        }
        if region.len() > 48 || !region.bytes().all(|b| alphanumeric(b) || b == b'-') {
            return Err((
                "s3_region",
                "Enter the bucket's signing region, for example us-east-1.",
            ));
        }
        if raw_prefix.starts_with('/')
            || prefix.len() > 120
            || (!prefix.is_empty()
                && prefix.split('/').any(|segment| {
                    matches!(segment, "" | "." | "..")
                        || !segment
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
                }))
        {
            return Err((
                "s3_prefix",
                "Use up to 120 letters, digits, dots, hyphens, underscores and tildes. Separate folders with / and omit a leading slash.",
            ));
        }
        if !reference.is_empty()
            && (reference == text(settings, "api_key") || reference.contains(':'))
        {
            return Err((
                "s3_credential",
                "Choose a separate S3 credential in the secret picker.",
            ));
        }
        if endpoint.is_empty() || name.is_empty() || region.is_empty() || reference.is_empty() {
            return Ok(None);
        }
        Ok(Some(Self {
            endpoint: endpoint.into(),
            name: name.into(),
            region: region.into(),
            prefix: if prefix.is_empty() {
                String::new()
            } else {
                format!("{prefix}/")
            },
            reference: reference.into(),
            enabled: settings.get("s3_enabled").and_then(|v| v.as_bool()) == Some(true),
        }))
    }

    pub(crate) fn saved(ctx: &ModuleContext) -> Result<Option<Self>, ModuleError> {
        let settings = ctx.settings().load(SettingsScope::Global)?;
        Ok(Self::parse(&settings).ok().flatten())
    }

    pub(super) fn url(&self, key: &str) -> String {
        format!("{}/{}/{key}", self.endpoint, self.name)
    }

    pub(crate) fn destination(&self) -> Destination {
        let endpoint = self.url(&self.prefix);
        // Only public routing fields define the destination. Key rotation
        // at the same bucket does not move or invalidate verified objects.
        let identity = format!(
            "{}\n{}\n{}\n{}",
            self.region, self.endpoint, self.name, self.prefix
        );
        Destination {
            id: format!("s3-{}", hex::encode(Sha256::digest(identity))),
            label: format!("s3://{}/{} ({})", self.name, self.prefix, self.region),
            endpoint: Some(endpoint),
        }
    }
}
