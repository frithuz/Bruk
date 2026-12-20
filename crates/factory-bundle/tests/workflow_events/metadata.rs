//! Reconstruct the independent launch inputs from the Git commit, the shipped
//! Markdown examples and OS readings. Never consult the desktop's catalog.
use super::output;
use anyhow::{Context, Result, ensure};
use factory_types::ChildCommand;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, path::Path};

const GIB: u64 = 1 << 30;
const CRATES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/..");

fn sha(bytes: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(bytes))
}

// These five documents have plain scalars and simple block lists. Preserve
// declaration order and the defaults included in the resolved identity.
pub fn definition(kind: &str, name: &str) -> Result<String> {
    let source = fs::read_to_string(format!(
        "{CRATES}/factory-workflows/builtins/{kind}/{name}.md"
    ))?;
    let (header, body) = source
        .strip_prefix("---\n")
        .and_then(|s| s.split_once("\n---\n"))
        .context("expected Markdown front matter")?;
    let value = |key: &str| {
        header
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{key}: ")))
            .with_context(|| format!("missing {key} in {kind}/{name}"))
    };
    ensure!(value("id")? == name, "wrong {kind} identity");
    let mut fields = json!({"id":name, "name":value("name")?, "description":value("description")?});
    if kind == "agents" {
        let (tools, skills) = header.split_once("\nskills:").context("missing skills")?;
        fn list(section: &str) -> Vec<&str> {
            section
                .lines()
                .filter_map(|line| line.trim().strip_prefix("- "))
                .collect()
        }
        fields.as_object_mut().unwrap().extend(
            json!({
                "extends":null, "provider":null, "model":null, "reasoning_effort":null,
                "sandbox":value("sandbox")?, "tools":{"allow":list(tools)}, "skills":list(skills),
                "subagents":[], "include_repo_instructions":true, "mcp":[]
            })
            .as_object()
            .unwrap()
            .clone(),
        );
    }
    fields["instructions"] = json!(body.trim());
    let definition = if kind == "agents" {
        json!([fields])
    } else {
        fields
    };
    Ok(sha(serde_json::to_vec(&definition)?))
}

fn bindings(states: &Value, output: &mut BTreeMap<String, String>) -> Result<()> {
    for state in states.as_object().context("missing states")?.values() {
        if let Some(invoke) = state.get("invoke") {
            let src = invoke["src"]
                .as_str()
                .context("missing invocation source")?;
            let name = src
                .strip_prefix("bruk.")
                .context("unexpected operation namespace")?;
            let (first, rest) = name.split_at_checked(1).context("invalid operation")?;
            output.insert(src.into(), format!("{}{rest}", first.to_ascii_uppercase()));
        }
        if let Some(children) = state.get("states") {
            bindings(children, output)?;
        }
    }
    Ok(())
}

fn fixture(profile: &Path, document: bool) -> Result<Value> {
    let repo = profile.join("projects/fixture");
    let name = if document {
        "documents"
    } else {
        "artifact-cycle"
    };
    let path = format!(".agents/bruk/workflows/{name}.yaml");
    let git = |args: [&str; 2]| {
        output(
            ChildCommand::new("/usr/bin/git")
                .args(args)
                .current_dir(&repo)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null"),
        )
        .context("reading the original workflow from Git")
    };
    let source = String::from_utf8(git(["show", &format!("HEAD:{path}")])?)?;
    if !document {
        ensure!(
            !source.contains("PRIVATE-EDIT")
                && fs::read_to_string(repo.join(path))?.contains("PRIVATE-EDIT"),
            "expected a definition edit after freeze"
        );
    }
    // The generated chart is JSON-compatible YAML with no annotations.
    let chart: Value = serde_json::from_str(&source)?;
    let execution = sha(serde_json::to_vec(&chart)?);
    let mut operations = BTreeMap::new();
    bindings(&chart["states"], &mut operations)?;
    let frozen = json!([1, format!("project/{name}"), execution, [], operations]);
    Ok(json!({
        "workflow.source_sha256":sha(source),
        "workflow.execution_sha256":execution,
        "frozen_execution_sha256":sha(serde_json::to_vec(&frozen)?),
        "repository.base_commit":String::from_utf8(git(["rev-parse","HEAD"])?)?.trim(),
    }))
}

fn system(tool: &str, args: &[&str]) -> Result<String> {
    let bytes = output(
        ChildCommand::new(tool)
            .args(args.iter().copied())
            .env_clear()
            .env("PATH", "/usr/bin:/bin"),
    )
    .with_context(|| format!("reading {tool}"))?;
    Ok(String::from_utf8(bytes)?.trim().to_owned())
}

pub fn available_bytes() -> Result<u64> {
    let stats = system("/usr/bin/vm_stat", &[])?;
    let page: u64 = stats
        .split_once("page size of ")
        .and_then(|(_, n)| n.split_whitespace().next())
        .context("vm_stat page size")?
        .parse()?;
    let pages = |label: &str| -> Result<u64> {
        let count = stats
            .lines()
            .find_map(|line| line.strip_prefix(label))
            .context("vm_stat pages")?;
        Ok(count.trim().trim_end_matches('.').parse()?)
    };
    Ok(page * (pages("Pages free:")? + pages("Pages speculative:")? + pages("Pages inactive:")?))
}

fn machine(case: &str, data: &Value, before: Option<u64>) -> Result<()> {
    let keys = data
        .as_object()
        .unwrap()
        .keys()
        .filter(|k| k.starts_with("system.") || k.starts_with("conditions."))
        .count();
    if !matches!(case, "large" | "small" | "document") {
        ensure!(keys == 0, "machine fields without a grant");
        return Ok(());
    }
    let mut expected = json!({
        "system.os_name":"macos",
        "system.os_build":system("/usr/bin/sw_vers",&["-buildVersion"])?,
        "system.os_version":system("/usr/bin/sw_vers",&["-productVersion"])?,
    });
    if case == "document" {
        let read = |key| system("/usr/sbin/sysctl", &["-n", key]);
        for (field, source) in [
            ("system.physical_cores", "hw.physicalcpu"),
            ("system.logical_cores", "hw.logicalcpu"),
            ("conditions.installed_bytes", "hw.memsize"),
        ] {
            expected[field] = json!(read(source)?.parse::<u64>()?);
        }
        expected["system.cpu_model"] = json!(read("machdep.cpu.brand_string")?);
        let first = before.context("missing memory baseline")?;
        let last = available_bytes()?;
        let available = data["conditions.available_bytes"]
            .as_u64()
            .context("missing available memory")?;
        ensure!(
            (first.min(last).saturating_sub(GIB)..=first.max(last) + GIB).contains(&available),
            "available memory outside vm_stat range"
        );
        expected["conditions.available_bytes"] = json!(available);
    } else {
        let (cores, installed, available) = if case == "large" {
            (10, 16, 9)
        } else {
            (8, 8, 3)
        };
        expected["system.cpu_model"] = json!(format!("Synthetic {case}"));
        expected["system.physical_cores"] = json!(cores);
        expected["system.logical_cores"] = json!(cores);
        expected["conditions.installed_bytes"] = json!(installed * GIB);
        expected["conditions.available_bytes"] = json!(available * GIB);
    }
    ensure!(
        keys == expected.as_object().unwrap().len() + 1
            && data["conditions.observed_ns"]
                .as_u64()
                .is_some_and(|n| n > 0),
        "unexpected or missing machine observations"
    );
    matches_fields(data, &expected)
}

pub fn matches_fields(data: &Value, expected: &Value) -> Result<()> {
    for (key, value) in expected.as_object().unwrap() {
        ensure!(data.get(key) == Some(value), "mismatch in {key}");
    }
    Ok(())
}

pub fn check(
    case: &str,
    profile: &Path,
    launch: &Value,
    workflow: &str,
    before: Option<u64>,
) -> Result<()> {
    let document = case == "document";
    let mut data = json!({});
    for (key, value) in launch.as_object().context("metadata attributes")? {
        if let Some(field) = key.strip_prefix("bruk.metadata.") {
            data[field] = value.clone();
        }
    }
    machine(case, &data, before)?;
    matches_fields(&data, &fixture(profile, document)?)?;
    let checkpoint = include_str!("../../../factory-workflow-runtime/src/checkpoint.rs");
    let runtime = checkpoint
        .split_once("const RUNTIME: &str = \"")
        .and_then(|(_, s)| s.split_once('"'))
        .context("runtime version")?
        .0;
    matches_fields(
        &data,
        &json!({
            "workflow.id":workflow, "partial":true, "settings.isolated_worktree":true,
            "settings.max_parallel_steps":if document {4}else{2},
            "modules":[{"id":"fixture.offline","version":"1.0.0"},{"id":"fixture.receiver","version":"1.0.0"},
                       {"id":"bruk.keychain","version":env!("CARGO_PKG_VERSION")}],
            "bruk_version":factory_types::BRUK_APP_VERSION, "runtime_version":runtime
        }),
    )?;
    ensure!(
        data.get("repository.dirty").is_none(),
        "unexpected parent checkout state"
    );
    ensure!(
        matches!(data["bruk_build"].as_str(), Some("debug" | "release")),
        "invalid build profile"
    );
    let mut agents = vec!["planner"];
    let mut skills = vec!["minimal-diffs"];
    if !document {
        let mut models = Vec::new();
        for item in data["models"].as_array().context("configured models")? {
            models.push((
                item["step_id"].as_str().context("configured step")?,
                item["model"].as_str(),
            ));
        }
        models.sort_unstable();
        ensure!(
            models
                == [
                    ("implementation.solve", Some("gpt-5.5")),
                    ("planning.write", Some("gpt-5.5")),
                    ("review.correctness", None),
                    ("review.style", None)
                ],
            "unexpected configured models"
        );
        agents.extend(["reviewer", "implementer"]);
        skills.push("test-verification");
    }
    for (kind, names) in [("agents", agents), ("skills", skills)] {
        let mut expected = names
            .iter()
            .map(|name| definition(kind, name))
            .collect::<Result<Vec<_>>>()?;
        let mut found = data[kind]
            .as_array()
            .context("missing definitions")?
            .iter()
            .map(|item| item["sha256"].as_str().context("missing definition digest"))
            .collect::<Result<Vec<_>>>()?;
        expected.sort_unstable();
        found.sort_unstable();
        ensure!(found == expected, "different {kind} digests");
    }
    Ok(())
}
