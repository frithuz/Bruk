//! Only the disable case needs a forwarding endpoint. It holds the first
//! successful PUT acknowledgement until the real app retires the grant.
use std::{
    collections::HashMap,
    net::{SocketAddr, TcpListener},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use factory_module_api::artifact::valid_uuid;
use factory_test_support::{Receiver, Request, Response, RustFs};

fn entry(path: &str, prefix: &str, suffix: &str) -> bool {
    path.strip_prefix(prefix)
        .and_then(|name| name.strip_suffix(suffix))
        .is_some_and(valid_uuid)
}

fn listing(xml: &[u8]) -> Result<Vec<String>> {
    let doc = roxmltree::Document::parse(std::str::from_utf8(xml)?)?;
    let root = doc.root_element();
    ensure!(
        root.has_tag_name("ListBucketResult"),
        "invalid bucket listing"
    );
    let mut keys = vec![];
    let mut complete = false;
    let mut count = None;
    for node in root.children().filter(|n| n.is_element()) {
        match node.tag_name().name() {
            "KeyCount" => {
                ensure!(count.is_none(), "duplicate key count");
                count = Some(node.text().context("missing key count")?.parse::<usize>()?);
            }
            "IsTruncated" => {
                ensure!(
                    !complete && node.text() == Some("false"),
                    "incomplete bucket listing"
                );
                complete = true;
            }
            "Contents" => {
                let mut names = node.children().filter(|n| n.has_tag_name("Key"));
                let key = names
                    .next()
                    .and_then(|n| n.text())
                    .context("missing object key")?;
                ensure!(
                    names.next().is_none()
                        && keys.len() < 2
                        && !keys.iter().any(|s| s == key)
                        && (entry(key, "approved/manifests/", ".json")
                            || entry(key, "approved/objects/", ".bin")),
                    "unexpected bucket object"
                );
                keys.push(key.to_owned());
            }
            _ => {}
        }
    }
    ensure!(
        complete && count.is_none_or(|n| n == keys.len()),
        "incomplete bucket listing"
    );
    Ok(keys)
}

pub(super) fn download(bucket: &RustFs) -> Result<HashMap<String, Vec<u8>>> {
    // The SDK and desktop are never involved in enumeration or download.
    let keys = listing(&bucket.try_get("?list-type=2")?)?;
    let mut objects = HashMap::new();
    for key in keys {
        let bytes = bucket.try_get(&format!("/{key}"))?;
        objects.insert(key, bytes);
    }
    Ok(objects)
}

fn forward(address: SocketAddr, req: &Request) -> Result<Response> {
    ensure!(
        entry(&req.path, "/test-archive/approved/manifests/", ".json"),
        "unexpected S3 request"
    );
    let url = format!("http://{address}{}", req.path);
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into();
    // Preserve the signed Host and Authorization headers. Never use them to
    // choose where to connect. RustFS is already bound to its own loopback port.
    let mut outbound = ureq::http::Request::builder()
        .method(req.method.as_str())
        .uri(url);
    for (name, value) in &req.headers {
        outbound = outbound.header(name, value);
    }
    let response = agent
        .run(outbound.body(req.body.as_slice())?)
        .map_err(|_| anyhow::anyhow!("failed to forward local S3 request"))?;
    let code = response.status().as_u16();
    ensure!(
        matches!(
            (req.method.as_str(), code),
            ("GET", 403 | 404) | ("PUT", 200)
        ),
        "unexpected local S3 response"
    );
    Ok(Response::new(code, []))
}

pub(super) fn delayed(address: SocketAddr, barrier: TcpListener) -> Result<Receiver> {
    Receiver::listen(0, 65536, move |request, cancel| {
        let reply = forward(address, request)?;
        if request.method == "PUT" {
            super::pause(&barrier, cancel)
        } else {
            Ok(reply)
        }
    })
}

#[test]
fn incomplete_or_unexpected_listings_cannot_trigger_downloads() {
    for xml in [
        "<ListBucketResult/>",
        "<ListBucketResult><IsTruncated>true</IsTruncated></ListBucketResult>",
        "<ListBucketResult><IsTruncated>false</IsTruncated><KeyCount>1</KeyCount></ListBucketResult>",
        "<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>../other</Key></Contents></ListBucketResult>",
    ] {
        assert!(listing(xml.as_bytes()).is_err());
    }
}
