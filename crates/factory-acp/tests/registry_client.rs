//! The registry client through the module test host: fetching, the offline copy, retries and
//! background refreshes.

mod support;

use std::{
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use factory_acp::registry::{
    CACHE_FILE, Freshness, REGISTRY_URL, RegistryClient, RegistryError, RegistryRefresher,
};
use factory_module_api::{CancelToken, services::HttpError, testing::HttpFixture};
use serde_json::json;
use support::{AGENT_ID, MAC, binary_agent, registry, serve_registry};

fn serve(host: &factory_module_api::testing::TestHost, version: &str) {
    serve_registry(
        host,
        &registry(vec![binary_agent(version, &[(MAC, b"zip")])]),
    );
}

fn offline(host: &factory_module_api::testing::TestHost) {
    host.http().fail(
        REGISTRY_URL,
        HttpError::Network {
            url: REGISTRY_URL.to_owned(),
            message: "the network is down".to_owned(),
        },
    );
}

fn version(snapshot: &factory_acp::registry::RegistrySnapshot) -> &str {
    &snapshot.registry.agent(AGENT_ID).unwrap().version
}

#[test]
fn fetches_once_and_answers_from_memory_until_the_copy_is_old() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    let ctx = host.context();
    let cancel = CancelToken::new();
    serve(&host, "1.0.0");

    let client = RegistryClient::new();
    let first = client.get(&ctx, Freshness::Recent, &cancel).unwrap();
    assert_eq!(version(&first), "1.0.0");
    assert_eq!(first.fetch_error, None);
    client.get(&ctx, Freshness::Recent, &cancel).unwrap();
    client.get(&ctx, Freshness::Recent, &cancel).unwrap();
    assert_eq!(host.http().requests().len(), 1);
    let request = &host.http().requests()[0];
    assert_eq!(request.url, REGISTRY_URL);
    assert_eq!(request.timeout_secs, Some(30));

    // An install or an update check asks for the registry as it is now.
    serve(&host, "1.1.0");
    let latest = client.get(&ctx, Freshness::Latest, &cancel).unwrap();
    assert_eq!(version(&latest), "1.1.0");
    assert_eq!(host.http().requests().len(), 2);

    // Once the copy is older than the refresh interval, it is fetched again.
    let impatient = RegistryClient::new().with_refresh_interval(Duration::ZERO);
    impatient.get(&ctx, Freshness::Recent, &cancel).unwrap();
    impatient.get(&ctx, Freshness::Recent, &cancel).unwrap();
    assert_eq!(host.http().requests().len(), 4);
}

#[test]
fn keeps_the_last_copy_in_the_cache_folder_for_offline_use() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    let ctx = host.context();
    let cancel = CancelToken::new();
    serve(&host, "1.0.0");
    let fetched = RegistryClient::new()
        .get(&ctx, Freshness::Recent, &cancel)
        .unwrap();
    let saved: serde_json::Value = serde_json::from_slice(
        &std::fs::read(host.storage().cache_root().join(CACHE_FILE)).unwrap(),
    )
    .unwrap();
    assert_eq!(saved["url"], REGISTRY_URL);
    // The document is kept as it came, fields this crate doesn't read included.
    assert_eq!(saved["registry"]["extensions"], json!([]));

    // Bruk starts again, offline.
    offline(&host);
    let client = RegistryClient::new();
    let copy = client.get(&ctx, Freshness::Recent, &cancel).unwrap();
    assert_eq!(version(&copy), "1.0.0");
    assert_eq!(copy.fetched_at_unix, fetched.fetched_at_unix);
    let error = copy.fetch_error.unwrap();
    assert!(error.contains("the network is down"), "{error}");
    assert_eq!(version(&client.cached(&ctx).unwrap()), "1.0.0");
    assert!(
        host.log().contains("the network is down"),
        "{:?}",
        host.log().messages()
    );
}

#[test]
fn without_a_copy_an_unreachable_registry_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    offline(&host);
    let client = RegistryClient::new();
    let err = client
        .get(&host.context(), Freshness::Recent, &CancelToken::new())
        .unwrap_err();
    assert!(matches!(err, RegistryError::Unavailable { .. }), "{err}");
    assert!(
        err.to_string()
            .starts_with("couldn't reach the ACP Registry"),
        "{err}"
    );
    assert!(client.cached(&host.context()).is_none());
}

#[test]
fn after_a_failure_recent_copies_wait_for_the_retry_interval() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    let ctx = host.context();
    let cancel = CancelToken::new();
    offline(&host);

    let client = RegistryClient::new();
    assert!(client.get(&ctx, Freshness::Recent, &cancel).is_err());
    assert!(client.get(&ctx, Freshness::Recent, &cancel).is_err());
    assert_eq!(host.http().requests().len(), 1, "it shouldn't retry yet");

    serve(&host, "1.0.0");
    assert!(client.get(&ctx, Freshness::Recent, &cancel).is_err());
    let latest = client.get(&ctx, Freshness::Latest, &cancel).unwrap();
    assert_eq!(version(&latest), "1.0.0");
    assert_eq!(host.http().requests().len(), 2);

    offline(&host);
    let eager = RegistryClient::new()
        .with_refresh_interval(Duration::ZERO)
        .with_retry_interval(Duration::ZERO);
    eager.get(&ctx, Freshness::Recent, &cancel).unwrap();
    eager.get(&ctx, Freshness::Recent, &cancel).unwrap();
    assert_eq!(host.http().requests().len(), 4);
}

#[test]
fn a_registry_in_a_newer_format_is_refused_and_the_last_copy_kept() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    let ctx = host.context();
    let cancel = CancelToken::new();
    serve(&host, "1.0.0");
    let client = RegistryClient::new();
    client.get(&ctx, Freshness::Recent, &cancel).unwrap();

    host.http().respond(
        REGISTRY_URL,
        HttpFixture::json(&json!({ "version": "2.0.0", "agents": [] })),
    );
    let snapshot = client.get(&ctx, Freshness::Latest, &cancel).unwrap();
    assert_eq!(version(&snapshot), "1.0.0");
    let error = snapshot.fetch_error.unwrap();
    assert!(error.contains("format 2.0.0"), "{error}");

    host.http().respond(REGISTRY_URL, HttpFixture::status(503));
    let snapshot = client.get(&ctx, Freshness::Latest, &cancel).unwrap();
    assert!(snapshot.fetch_error.unwrap().contains("503"));
}

#[test]
fn cancelling_a_fetch_is_not_a_failure() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    serve(&host, "1.0.0");
    let cancelled = CancelToken::new();
    cancelled.cancel();
    let client = RegistryClient::new();
    assert_eq!(
        client
            .get(&host.context(), Freshness::Recent, &cancelled)
            .unwrap_err(),
        RegistryError::Cancelled
    );
    // No failure was recorded, so the next call fetches straight away.
    client
        .get(&host.context(), Freshness::Recent, &CancelToken::new())
        .unwrap();
}

#[test]
fn the_registry_needs_the_network_capability() {
    let dir = tempfile::tempdir().unwrap();
    let host = factory_module_api::testing::TestHost::new(
        factory_module_api::ModuleId::from_static("bruk.test-agent"),
        dir.path(),
    )
    .with_capabilities([factory_module_api::Capability::Storage]);
    serve(&host, "1.0.0");
    let err = RegistryClient::new()
        .get(&host.context(), Freshness::Recent, &CancelToken::new())
        .unwrap_err();
    assert!(
        err.to_string().contains("cdn.agentclientprotocol.com"),
        "{err}"
    );
}

#[test]
#[allow(
    clippy::disallowed_methods,
    reason = "nothing says when the refresher has kept the first fetch's answer, so the test polls for it"
)]
fn the_refresher_fetches_at_start_and_stops_when_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let host = support::host(dir.path());
    serve(&host, "1.0.0");
    let client = Arc::new(RegistryClient::new());

    let refresher = RegistryRefresher::start(client.clone(), host.context());
    assert!(host.http().wait_for_requests(1, Duration::from_secs(10)));
    // The request counts as soon as it's made, and stopping cancels a fetch under way: wait for
    // its answer to be kept first.
    let deadline = Instant::now() + Duration::from_secs(10);
    while client.cached(&host.context()).is_none() {
        assert!(Instant::now() < deadline, "the first fetch was never kept");
        thread::sleep(Duration::from_millis(5));
    }
    refresher.stop();
    let requests = host.http().requests().len();
    assert_eq!(requests, 1);
    assert_eq!(version(&client.cached(&host.context()).unwrap()), "1.0.0");

    // Refreshing periodically: with no interval, it fetches again and again until dropped.
    let eager = Arc::new(
        RegistryClient::new()
            .with_refresh_interval(Duration::ZERO)
            .with_retry_interval(Duration::ZERO),
    );
    let refresher = RegistryRefresher::start(eager, host.context());
    assert!(
        host.http()
            .wait_for_requests(requests + 3, Duration::from_secs(10))
    );
    // Dropping it returns once its thread has ended, so nothing fetches after.
    drop(refresher);
    let after_drop = host.http().requests().len();
    assert!(after_drop >= requests + 3, "{after_drop}");
}
