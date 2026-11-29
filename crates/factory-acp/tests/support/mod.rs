//! Fixtures shared by the integration tests: a test host for a Mac, archives, and registry
//! documents.

#![allow(dead_code)]

pub mod npm;

use std::{
    io::{Cursor, Write},
    path::Path,
};

use factory_acp::registry::{REGISTRY_HOST, REGISTRY_URL};
use factory_module_api::{
    Capability, HostInfo, ModuleId,
    testing::{HttpFixture, TestHost},
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

pub const AGENT_ID: &str = "test-acp";
pub const ARCHIVE_HOST: &str = "github.com";
pub const MAC: &str = "darwin-aarch64";
pub const INTEL_MAC: &str = "darwin-x86_64";

/// A host for an Apple silicon Mac that grants what an agent module asks for: storage, and the
/// registry's and the archives' hosts.
pub fn host(dir: &Path) -> TestHost {
    host_on(dir, "aarch64")
}

pub fn host_on(dir: &Path, arch: &str) -> TestHost {
    TestHost::new(ModuleId::from_static("bruk.test-agent"), dir)
        .with_capabilities([
            Capability::Storage,
            Capability::network([REGISTRY_HOST, ARCHIVE_HOST]),
        ])
        .with_host_info(HostInfo::new("0.0.0-test").with_os("macos").with_arch(arch))
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub enum Entry {
    File(&'static str, Vec<u8>, u32),
    Dir(&'static str),
    Symlink(&'static str, &'static str),
}

pub fn file(name: &'static str, body: impl Into<Vec<u8>>, mode: u32) -> Entry {
    Entry::File(name, body.into(), mode)
}

pub fn zip(entries: &[Entry]) -> Vec<u8> {
    use zip::{CompressionMethod, write::SimpleFileOptions};

    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for entry in entries {
        match entry {
            Entry::File(name, body, mode) => {
                let options = SimpleFileOptions::default()
                    .compression_method(CompressionMethod::Deflated)
                    .unix_permissions(*mode);
                writer.start_file(*name, options).unwrap();
                writer.write_all(body).unwrap();
            }
            Entry::Dir(name) => writer
                .add_directory(*name, SimpleFileOptions::default())
                .unwrap(),
            Entry::Symlink(name, target) => writer
                .add_symlink(*name, *target, SimpleFileOptions::default())
                .unwrap(),
        }
    }
    writer.finish().unwrap().into_inner()
}

pub fn tar_gz(entries: &[Entry]) -> Vec<u8> {
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut builder = tar::Builder::new(encoder);
    for entry in entries {
        let mut header = tar::Header::new_gnu();
        match entry {
            Entry::File(name, body, mode) => {
                header.set_entry_type(tar::EntryType::Regular);
                header.set_size(body.len() as u64);
                header.set_mode(*mode);
                header.set_cksum();
                builder
                    .append_data(&mut header, name, body.as_slice())
                    .unwrap();
            }
            Entry::Dir(name) => {
                header.set_entry_type(tar::EntryType::Directory);
                header.set_size(0);
                header.set_mode(0o755);
                header.set_cksum();
                builder
                    .append_data(&mut header, name, std::io::empty())
                    .unwrap();
            }
            Entry::Symlink(name, target) => {
                header.set_entry_type(tar::EntryType::Symlink);
                header.set_size(0);
                header.set_mode(0o777);
                builder.append_link(&mut header, name, target).unwrap();
            }
        }
    }
    builder.into_inner().unwrap().finish().unwrap()
}

/// What the test agent's archive holds: the adapter, a program it runs from beside it (as
/// Claude's `claude-agent-acp` runs `claude`), and a data file in a folder.
pub fn agent_archive(version: &str) -> Vec<u8> {
    zip(&[
        file(
            "test-agent-acp",
            format!("#!/bin/sh\necho adapter {version}\n"),
            0o755,
        ),
        file(
            "test-agent",
            format!("#!/bin/sh\necho agent {version}\n"),
            0o755,
        ),
        Entry::Dir("lib/"),
        file("lib/data.txt", "data", 0o644),
    ])
}

pub fn archive_url(version: &str, platform: &str) -> String {
    format!(
        "https://{ARCHIVE_HOST}/acme/test-agent-acp/releases/download/v{version}/test-agent-acp-{platform}.zip"
    )
}

/// A registry entry offering `archives` (platform, bytes), each with its real SHA-256.
pub fn binary_agent(version: &str, archives: &[(&str, &[u8])]) -> Value {
    let binary: Map<String, Value> = archives
        .iter()
        .map(|(platform, bytes)| {
            (
                (*platform).to_owned(),
                json!({
                    "archive": archive_url(version, platform),
                    "cmd": "./test-agent-acp",
                    "args": ["--acp"],
                    "env": { "TEST_AGENT_AUTO_UPDATE": "0" },
                    "sha256": sha256_hex(bytes),
                }),
            )
        })
        .collect();
    json!({
        "id": AGENT_ID,
        "name": "Test Agent",
        "version": version,
        "description": "An agent for tests",
        "authors": ["Acme"],
        "license": "proprietary",
        "license_url": "https://acme.example/terms",
        "distribution": { "binary": binary },
    })
}

pub fn registry(agents: Vec<Value>) -> Value {
    json!({ "version": "1.0.0", "agents": agents, "extensions": [] })
}

pub fn serve_registry(host: &TestHost, document: &Value) {
    host.http()
        .respond(REGISTRY_URL, HttpFixture::json(document));
}

/// Serves a registry offering `version` for an Apple silicon Mac, and its archive.
pub fn serve_version(host: &TestHost, version: &str) -> Vec<u8> {
    let archive = agent_archive(version);
    serve_registry(
        host,
        &registry(vec![binary_agent(version, &[(MAC, &archive)])]),
    );
    host.http()
        .respond(archive_url(version, MAC), HttpFixture::ok(archive.clone()));
    archive
}
