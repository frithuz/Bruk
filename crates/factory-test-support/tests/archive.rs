//! The standalone exporter can exercise the archive protocol with no server.
use factory_module_api::artifact::{CHUNK_BYTES, MAX_BYTES};
use factory_test_support::Archive;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const URL: &str = "/archive/40dd267f-20a5-4447-aa39-62c33beeef0b";
const VERSION: &str = "18414684-11e6-4c79-ba21-8bc14489c76c";

fn record(data: &[u8], contents: bool) -> Value {
    json!({"version":1,"contents":contents,"artifact":{
        "version_id":VERSION,"byte_count":data.len(),"sha256":hex::encode(Sha256::digest(data))
    }})
}

fn put(archive: &mut Archive, offset: usize, bytes: &[u8], status: u16) {
    let (result, item) = archive.accept("PUT", &format!("{URL}/{offset}"), bytes);
    assert_eq!(
        result.status,
        status,
        "offset={offset} size={}",
        bytes.len()
    );
    assert!(result.body.is_empty() && item.is_none());
}

fn commit(archive: &mut Archive, path: &str, payload: &Value, status: u16) {
    let (result, item) = archive.accept("POST", path, &serde_json::to_vec(payload).unwrap());
    assert_eq!(result.status, status, "{path}, {payload}");
    if status == 201 {
        let item = item.unwrap();
        assert_eq!(item.contents, payload["contents"]);
        assert_eq!(item.version_id, VERSION);
        assert_eq!(item.byte_count, payload["artifact"]["byte_count"]);
        assert_eq!(item.sha256, payload["artifact"]["sha256"]);
        assert_eq!(result.body, item.sha256.as_bytes());
    } else {
        assert!(result.body.is_empty() && item.is_none());
    }
}

#[test]
fn retries_must_match_both_chunk_boundaries_and_commit_identity() {
    let mut archive = Archive::default();
    let mut data: Vec<_> = (0u8..=255).cycle().take(CHUNK_BYTES).collect();
    data.extend_from_slice(b"tail");
    let file = record(&data, true);
    let first = &data[..CHUNK_BYTES];
    put(&mut archive, 0, first, 204);
    put(&mut archive, 0, b"wrong", 409);
    commit(&mut archive, URL, &file, 409);
    put(&mut archive, 0, first, 204);
    put(&mut archive, 0, &first[..64], 409);
    put(&mut archive, 64, &first[64..], 409);
    put(&mut archive, CHUNK_BYTES + 1, b"gap", 409);
    put(&mut archive, CHUNK_BYTES, b"tail", 204);
    put(&mut archive, CHUNK_BYTES, b"fail", 409);
    commit(&mut archive, URL, &record(&data, false), 409);
    commit(&mut archive, URL, &record(&vec![0; data.len()], true), 409);
    assert_eq!(archive.committed().count(), 0);
    commit(&mut archive, URL, &file, 201);
    put(&mut archive, CHUNK_BYTES, b"tail", 204);
    put(&mut archive, data.len(), b"extra", 409);
    commit(&mut archive, URL, &file, 201);
    let mut changed = file.clone();
    changed["artifact"]["media_type"] = json!("text/plain");
    commit(&mut archive, URL, &changed, 409);
    changed["artifact"]["version_id"] = json!(&URL[9..]);
    commit(&mut archive, URL, &changed, 409);
    assert_eq!(
        archive.committed().collect::<Vec<_>>(),
        [(&URL[9..], &file)]
    );
}

#[test]
fn even_adjacent_one_byte_chunks_cannot_be_replayed_as_one() {
    let mut archive = Archive::default();
    for i in 0..130 {
        put(&mut archive, i, b"x", 204);
    }
    for i in [0, 1, 63, 64, 127, 128] {
        put(&mut archive, i, b"x", 204);
        put(&mut archive, i, b"xx", 409);
    }
    commit(&mut archive, URL, &record(&[b'x'; 130], true), 201);
}

#[test]
fn malformed_records_and_missing_bytes_do_not_reserve_delivery_slots() {
    let mut archive = Archive::default();
    let path = |id| format!("/archive/00000000-0000-0000-0000-{id:012x}");
    let inventory = record(b"inventory", false);
    let file = record(b"inventory", true);
    for i in 0..24 {
        let path = path(i);
        commit(&mut archive, &path, &json!({}), 400);
        commit(&mut archive, &path, &file, 409);
        assert_eq!(
            archive.accept("PUT", &format!("{path}/1"), b"x").0.status,
            409
        );
    }
    for i in 0..16 {
        commit(&mut archive, &path(i), &inventory, 201);
    }
    commit(&mut archive, &path(16), &inventory, 403);
    commit(&mut archive, &path(0), &inventory, 201);
    commit(&mut archive, &path(0), &file, 409);
    assert_eq!(
        archive
            .accept("PUT", &format!("{}/0", path(0)), b"inventory")
            .0
            .status,
        409
    );
    assert_eq!(archive.committed().count(), 16);
}

#[test]
fn canonical_paths_and_commit_fields_are_required() {
    let mut archive = Archive::default();
    for path in [
        URL.into(),
        format!("{URL}/"),
        format!("{URL}/0/"),
        format!("{URL}/+0"),
        format!("{URL}/000000000"),
        format!("{URL}/0?query"),
        format!("{}/0", URL.to_uppercase()),
        format!("{URL}x/0"),
    ] {
        assert_eq!(archive.accept("PUT", &path, b"x").0.status, 400, "{path}");
    }
    assert_eq!(archive.accept("GET", URL, b"").0.status, 400);
    assert_eq!(archive.accept("POST", URL, b"malformed").0.status, 400);
    assert_eq!(
        archive
            .accept("POST", URL, &vec![0; CHUNK_BYTES + 1])
            .0
            .status,
        400
    );
    let valid = record(b"", true);
    commit(&mut archive, &format!("{URL}/0"), &valid, 400);
    for (field, value) in [
        ("byte_count", json!(-1)),
        ("byte_count", json!(1.5)),
        ("byte_count", json!(MAX_BYTES + 1)),
        ("version_id", json!(VERSION.to_uppercase())),
        ("sha256", json!("A".repeat(64))),
        ("sha256", json!("a".repeat(63))),
    ] {
        let mut payload = valid.clone();
        payload["artifact"][field] = value;
        commit(&mut archive, URL, &payload, 400);
    }
    for (field, value) in [
        ("version", json!(2)),
        ("contents", json!("true")),
        ("extra", json!(false)),
    ] {
        let mut payload = valid.clone();
        payload[field] = value;
        commit(&mut archive, URL, &payload, 400);
    }
    commit(&mut archive, URL, &valid, 201);
}

#[test]
fn stage_8_mib_in_64_kib_chunks_only() {
    let mut archive = Archive::default();
    put(&mut archive, 0, &[], 400);
    put(&mut archive, 0, &vec![1; CHUNK_BYTES + 1], 400);
    let data = vec![0xaa; MAX_BYTES as usize];
    for (index, chunk) in data.chunks(CHUNK_BYTES).enumerate() {
        put(&mut archive, index * CHUNK_BYTES, chunk, 204);
    }
    put(&mut archive, data.len(), b"x", 409);
    commit(&mut archive, URL, &record(&data, true), 201);
}
