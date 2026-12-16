//! Path-style S3 over the host's cancellable HTTP service. No SDK credential
//! lookup, redirects, URL parameters or ambient cloud configuration.
use super::Bucket;
use chrono::Utc;
use factory_module_api::{
    CancelToken, ModuleContext, ModuleError,
    artifact::Outcome,
    services::{HttpError, HttpMethod, HttpRequest, HttpResponse},
};
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

pub(super) struct Client<'a> {
    bucket: &'a Bucket,
    ctx: &'a ModuleContext,
    cancel: &'a CancelToken,
}

impl<'a> Client<'a> {
    pub(super) fn new(bucket: &'a Bucket, ctx: &'a ModuleContext, cancel: &'a CancelToken) -> Self {
        Self {
            bucket,
            ctx,
            cancel,
        }
    }

    // The picker can be cleared or its value rotated between any two
    // requests, independently of the module's saved settings.
    fn authorize(&self, request: &mut HttpRequest) -> Result<(), Outcome> {
        let valid_pair = |(access, secret): (&str, &str)| {
            !access.is_empty()
                && access
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                && !secret.is_empty()
                && secret.bytes().all(|b| b.is_ascii_graphic())
        };
        let credential = self
            .ctx
            .secrets()
            .get_picked(&self.bucket.reference)
            .ok()
            .flatten()
            .ok_or(Outcome::Rejected {})?;
        let (access, secret) = credential
            .expose()
            .split_once(':')
            .filter(|pair| valid_pair(*pair))
            .ok_or(Outcome::Rejected {})?;
        sign(request, &self.bucket.region, access, secret);
        Ok(())
    }

    fn send(&self, mut request: HttpRequest) -> Result<HttpResponse, Outcome> {
        if self.cancel.is_cancelled() {
            return Err(Outcome::Cancelled {});
        }
        self.authorize(&mut request)?;
        // Resolving a credential may have waited for a Keychain prompt.
        if self.cancel.is_cancelled()
            || Bucket::saved(self.ctx).ok().flatten().as_ref() != Some(self.bucket)
        {
            return Err(Outcome::Cancelled {});
        }
        let write = request.method == HttpMethod::Put;
        self.ctx
            .http()
            .send(request.with_timeout_secs(15), self.cancel)
            .map_err(|error| match error {
                HttpError::Cancelled => Outcome::Cancelled {},
                HttpError::Denied { .. }
                | HttpError::InvalidUrl { .. }
                | HttpError::TooLarge { .. } => Outcome::Rejected {},
                _ if write => Outcome::Unknown {},
                _ => Outcome::Retryable {},
            })
    }

    fn get(&self, key: &str) -> Result<HttpResponse, Outcome> {
        self.send(HttpRequest::get(self.bucket.url(key)))
    }

    /// Reuse matching content without sending bytes again. A missing key can
    /// return 403 instead of 404 if the credential cannot list the bucket.
    pub(super) fn create_or_read(
        &self,
        key: &str,
        data: Vec<u8>,
        mime: &str,
    ) -> Result<HttpResponse, Outcome> {
        let existing = self.get(key)?;
        match existing.status {
            200 => Ok(existing),
            403 | 404 => self.put(key, data, mime, None),
            other => Err(status(other)),
        }
    }

    /// Only a manifest's transition from incomplete to verified can replace
    /// an object. A racing writer or a lost reply is resolved by reading back
    /// the winner. The caller must compare that object's actual bytes.
    pub(super) fn put(
        &self,
        key: &str,
        data: Vec<u8>,
        mime: &str,
        etag: Option<&str>,
    ) -> Result<HttpResponse, Outcome> {
        let request = HttpRequest::new(HttpMethod::Put, self.bucket.url(key))
            .with_body(data)
            .with_header("content-type", mime);
        let request = match etag {
            Some(tag)
                if tag.starts_with('"')
                    && tag.ends_with('"')
                    && tag.len() <= 256
                    && tag.bytes().all(|b| b.is_ascii_graphic()) =>
            {
                request.with_header("if-match", tag)
            }
            Some(_) => return Err(Outcome::Rejected {}),
            None => request.with_header("if-none-match", "*"),
        };
        match self.send(request) {
            Ok(reply) if reply.is_success() || reply.status == 412 => (),
            Ok(reply) => return Err(status(reply.status)),
            Err(Outcome::Unknown {}) => (),
            Err(error) => return Err(error),
        }
        match self.get(key) {
            Ok(found) if found.status == 200 => Ok(found),
            Err(Outcome::Cancelled {}) => Err(Outcome::Cancelled {}),
            _ => Err(Outcome::Unknown {}),
        }
    }
}

fn status(status: u16) -> Outcome {
    match status {
        408 | 409 | 429 | 500..=599 => Outcome::Retryable {},
        _ => Outcome::Rejected {},
    }
}

impl Bucket {
    pub(crate) fn test(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
        const PROBE: &[u8] = b"Bruk S3 connection test\n";
        let cancel = CancelToken::new();
        let client = Client::new(self, ctx, &cancel);
        let key = format!("{}connection.txt", self.prefix);
        let result = client.put(&key, PROBE.to_vec(), "text/plain", None);
        match result {
            Ok(found) if found.body == PROBE => Ok(()),
            Err(Outcome::Retryable {} | Outcome::Unknown {}) => Err(ModuleError::other(
                "Could not verify the S3 test object. Check the network and bucket access.",
            )),
            _ => Err(ModuleError::invalid_input(
                "Check the S3 endpoint, bucket, region, ACCESS_KEY_ID:SECRET_ACCESS_KEY credential and read/write access to the prefix.",
            )),
        }
    }
}

// AWS Signature Version 4 for the restricted request vocabulary above. All
// path segments consist only of unreserved ASCII. Header names are lowercase
// and sorted by HttpRequest's BTreeMap, values have no surrounding whitespace.
fn sign(request: &mut HttpRequest, region: &str, access: &str, secret: &str) {
    let uri: http::Uri = request.url.parse().expect("validated S3 URL");
    let timestamp = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let date = &timestamp[..8];
    let digest = hex::encode(Sha256::digest(request.body.as_deref().unwrap_or_default()));
    request
        .headers
        .insert("host".into(), uri.authority().unwrap().to_string());
    request
        .headers
        .insert("x-amz-date".into(), timestamp.clone());
    request
        .headers
        .insert("x-amz-content-sha256".into(), digest.clone());
    let names = request
        .headers
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(";");
    let headers = request
        .headers
        .iter()
        .map(|(k, v)| format!("{k}:{v}\n"))
        .collect::<String>();
    let canonical = format!(
        "{}\n{}\n\n{headers}\n{names}\n{digest}",
        request.method,
        uri.path()
    );
    let scope = format!("{date}/{region}/s3/aws4_request");
    let message = format!(
        "AWS4-HMAC-SHA256\n{timestamp}\n{scope}\n{}",
        hex::encode(Sha256::digest(canonical))
    );
    let mac = |key: &[u8], input: &str| {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
        mac.update(input.as_bytes());
        mac.finalize().into_bytes()
    };
    let mut key = mac(format!("AWS4{secret}").as_bytes(), date);
    for part in [region, "s3", "aws4_request"] {
        key = mac(&key, part);
    }
    let signature = hex::encode(mac(&key, &message));
    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={access}/{scope}, SignedHeaders={names}, Signature={signature}"
    );
    request
        .headers
        .insert("authorization".into(), authorization);
}
