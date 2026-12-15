use super::*;
use crate::http::{HttpTransport, TransportResponse};
use factory_module_api::services::{HttpError, HttpMethod};
use std::{
    sync::mpsc::{self, Sender},
    time::Duration,
};

type Response = (u16, &'static str);
const ACCEPT: Response = (200, "{}");
const LOST: Response = (0, "");
const WAIT: Duration = Duration::from_secs(4);

struct Post {
    url: String,
    bytes: Vec<u8>,
    reply: Sender<Response>,
}

struct Script(Sender<Post>);
impl HttpTransport for Script {
    fn send(
        &self,
        method: HttpMethod,
        url: &str,
        headers: &BTreeMap<String, String>,
        body: Option<&[u8]>,
        timeout: Option<Duration>,
    ) -> Result<TransportResponse, HttpError> {
        assert_eq!(method, HttpMethod::Post);
        assert_eq!(timeout, Some(WAIT));
        assert_eq!(headers["content-type"], "application/json");
        let (reply, rx) = mpsc::channel();
        self.0
            .send(Post {
                url: url.to_owned(),
                bytes: body.unwrap().to_vec(),
                reply,
            })
            .unwrap();
        let (status, body) = rx.recv_timeout(WAIT).expect("missing scripted response");
        if status == 0 {
            return Err(HttpError::Network {
                url: url.to_owned(),
                message: "private".into(),
            });
        }
        let mut headers = BTreeMap::from([(
            "content-type".into(),
            "application/json; charset=utf-8".into(),
        )]);
        if status == 429 {
            headers.insert("retry-after".into(), "600".into());
        }
        Ok(TransportResponse {
            status,
            headers,
            body: Box::new(body.as_bytes()),
        })
    }
}

fn start(path: &std::path::Path) -> (ModuleHost, Receiver<Post>) {
    let (tx, rx) = mpsc::channel();
    let host = ModuleHost::start(
        ModuleHostConfig::new(path).with_transport(Arc::new(Script(tx))),
        vec![],
    );
    let mut page = page(&host);
    grant(&mut page);
    save(&host, &page).unwrap();
    (host, rx)
}

pub(super) fn emit(t: &Telemetry) {
    let schema = serde_json::from_str(DOCUMENT).unwrap();
    let event = serde_json::from_str(EVENT).unwrap();
    t.submit_workflow(&t.workflow_routes(), &event, Some(&schema));
}

fn deliver(script: &[Response], include_metadata: bool) -> Health {
    let dir = tempfile::tempdir().unwrap();
    let (host, rx) = start(dir.path());
    let t = &host.telemetry;
    let status = lock(&t.0.routes).workflows[LOGS].status.clone();
    if include_metadata {
        t.submit_workflow(
            &t.workflow_routes(),
            &serde_json::from_str(METADATA).unwrap(),
            None,
        );
    }
    emit(t);
    let mut first = None;
    for response in script {
        let post = rx.recv_timeout(WAIT).unwrap();
        assert_eq!(post.url, COLLECTOR);
        let wire: Value = serde_json::from_slice(&post.bytes).unwrap();
        let records = wire["resourceLogs"][0]["scopeLogs"][0]["logRecords"]
            .as_array()
            .unwrap();
        assert_eq!(records.len(), 1 + usize::from(include_metadata));
        assert_eq!(first.get_or_insert(post.bytes.clone()), &post.bytes);
        post.reply.send(*response).unwrap();
    }
    t.shutdown_and_wait_for_tests();
    assert!(rx.try_recv().is_err());
    let health = *lock(&status);
    assert!(!delivery_status(health, t.now_ns()).contains("private"));
    health
}

#[test]
fn otlp_retries_same_bytes_and_reports_exhausted_or_lost_delivery() {
    let health = deliver(&[LOST, (503, ""), (408, ""), ACCEPT], false);
    assert!(health.last_success_ns.is_some());
    assert_eq!((health.retries, health.dropped, health.rejected), (3, 0, 0));
    let health = deliver(&[LOST; 4], false);
    assert_eq!((health.retries, health.uncertain), (3, 1));
    assert!(delivery_status(health, 0).contains("1 uncertain"));
    let health = deliver(&[(429, "")], false);
    assert_eq!((health.retries, health.dropped), (0, 1));
    assert_eq!(
        delivery::retry_after("Sun, 06 Nov 1994 08:49:37 GMT"),
        Some(0)
    );
    assert_eq!(delivery::retry_after("2"), Some(2000));
}

#[test]
fn partial_auth_bad_data_and_unconfirmed_responses_are_final() {
    let partial = deliver(
        &[(
            200,
            r#"{"partialSuccess":{"rejectedLogRecords":"1","errorMessage":"private"}}"#,
        )],
        true,
    );
    assert_eq!(
        (partial.retries, partial.rejected, partial.dropped),
        (0, 1, 0)
    );
    assert!(partial.last_success_ns.is_some());
    assert!(delivery_status(partial, 0).contains("1 rejected"));
    let warning = deliver(
        &[(
            200,
            r#"{"partialSuccess":{"rejectedLogRecords":0,"errorMessage":"private"}}"#,
        )],
        false,
    );
    assert!(warning.last_success_ns.is_some());
    let extension = deliver(&[(200, r#"{"newField":1}"#)], false);
    assert!(extension.last_success_ns.is_some());
    let ambiguous = deliver(&[LOST, (401, "private")], false);
    assert_eq!((ambiguous.uncertain, ambiguous.rejected), (1, 0));
    for status in [400, 401, 403, 307, 500] {
        let health = deliver(&[(status, "private")], false);
        assert_eq!((health.retries, health.rejected), (0, 1));
        assert_eq!(
            health.error.unwrap().contains("Access denied"),
            matches!(status, 401 | 403)
        );
    }
    for bad in [
        "",
        "private",
        r#"{"partialSuccess":{"rejectedLogRecords":"2"}}"#,
    ] {
        let health = deliver(&[(200, bad)], false);
        assert_eq!((health.uncertain, health.retries), (1, 0));
        assert!(health.last_success_ns.is_none());
    }
}

#[test]
fn a_stalled_logs_receiver_cannot_block_producers_metrics_or_revocation() {
    let dir = tempfile::tempdir().unwrap();
    let (host, rx) = start(dir.path());
    let t = &host.telemetry;
    let old = t.workflow_routes();
    emit(t);
    let held = rx.recv_timeout(WAIT).unwrap();
    assert_eq!(held.url, COLLECTOR);
    let event = serde_json::from_str(EVENT).unwrap();
    let schema = serde_json::from_str(DOCUMENT).unwrap();
    for _ in 0..=delivery::CAPACITY {
        t.submit_workflow(&old, &event, Some(&schema));
    }
    assert_eq!(t.health(LOGS).unwrap().dropped, 1);
    let page = host.telemetry_page().unwrap();
    let row = page
        .schema
        .items()
        .find(|row| row.id() == "logs.health")
        .unwrap();
    assert!(matches!(row, SettingsItem::InfoRow(row) if row.value.contains("1 dropped")));
    let metrics = "https://metrics.invalid/v1/metrics";
    host.direct_otlp(
        metrics,
        "",
        Grant {
            metrics: true,
            ..Default::default()
        },
        None,
    )
    .unwrap();
    t.start(Operation::Run).finish(Outcome::Success);
    let post = rx.recv_timeout(WAIT).unwrap();
    assert_eq!(post.url, metrics);
    let text = String::from_utf8(post.bytes).unwrap();
    for private in [
        "run.metadata",
        "cpu_model",
        "Apple M4",
        "sha256",
        "publishing",
    ] {
        assert!(!text.contains(private));
    }
    post.reply.send(ACCEPT).unwrap();
    let done = lock(&t.0.routes)
        .workflows
        .get_mut(LOGS)
        .unwrap()
        .done
        .take()
        .unwrap();
    let mut changed = page;
    changed
        .values
        .insert("logs.endpoint".into(), json!("https://new.invalid/v1/logs"));
    changed.refresh_workflow_permissions("logs.endpoint");
    grant(&mut changed);
    save(&host, &changed).unwrap();
    held.reply.send(LOST).unwrap();
    done.recv_timeout(WAIT).unwrap();
    t.submit_workflow(&old, &event, Some(&schema));
    t.shutdown_and_wait_for_tests();
    assert!(rx.try_recv().is_err());
}
