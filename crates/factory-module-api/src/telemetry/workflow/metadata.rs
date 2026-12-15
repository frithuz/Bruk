//! Version 1 of the host-only launch snapshot. Absence is unknown. The
//! arrays keep a definition's ID and digests together under field filtering.
use super::{identity, valid_id};
use serde::{Deserialize, Serialize};

pub const MAX_ITEMS: usize = 64;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunMetadata {
    pub partial: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow: Option<Chart>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub composites: Vec<Chart>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frozen_execution_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<Revision>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<Revision>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<ConfiguredModel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<Settings>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modules: Vec<Module>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bruk_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bruk_build: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<Repository>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<System>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conditions: Option<Conditions>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Chart {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_sha256: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Revision {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ConfiguredModel {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_parallel_steps: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_concurrent_subagents: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_timeout_seconds: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub isolated_worktree: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Module {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Repository {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dirty: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_sha256: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct System {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os_build: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub architecture: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hardware_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub physical_cores: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logical_cores: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub performance_cores: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub efficiency_cores: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_cores: Option<u16>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Conditions {
    pub observed_ns: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installed_bytes: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub available_bytes: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_pressure: Option<MemoryPressure>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub power_source: Option<PowerSource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub low_power_mode: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thermal_state: Option<ThermalState>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryPressure {
    Normal,
    Warning,
    Critical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerSource {
    Ac,
    Battery,
    Ups,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThermalState {
    Nominal,
    Fair,
    Serious,
    Critical,
}

pub(super) fn token(s: &str) -> bool {
    s.len() <= 96
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
}

pub(super) fn model(s: &str) -> bool {
    s.len() <= 96
        && s.split('/').count() <= 2
        && s.split('/').all(|part| part.split(':').all(token))
}

fn hardware(s: &str) -> bool {
    s.len() <= 96
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" .,_()+-".contains(&b))
}

fn digest(s: &Option<String>) -> bool {
    s.as_ref().is_none_or(|s| valid_id(s, 64))
}

impl Conditions {
    pub(super) fn valid(&self) -> bool {
        self.observed_ns > 0
            && self.observed_ns <= i64::MAX as u64
            && self.installed_bytes.is_none_or(|n| n > 0)
            && self.available_bytes.is_none_or(|n| n >= 0)
            && self
                .installed_bytes
                .zip(self.available_bytes)
                .is_none_or(|(total, free)| free <= total)
    }
}

impl System {
    fn valid(&self) -> bool {
        let core_limit = self
            .physical_cores
            .or(self.logical_cores)
            .unwrap_or(u16::MAX);
        let classified = u32::from(self.performance_cores.unwrap_or(0))
            + u32::from(self.efficiency_cores.unwrap_or(0));
        [
            &self.os_name,
            &self.os_version,
            &self.os_build,
            &self.architecture,
            &self.hardware_model,
            &self.cpu_model,
            &self.gpu_model,
        ]
        .into_iter()
        .flatten()
        .all(|s| hardware(s))
            && self.physical_cores != Some(0)
            && self.logical_cores != Some(0)
            && self.gpu_cores != Some(0)
            && self
                .physical_cores
                .zip(self.logical_cores)
                .is_none_or(|(p, l)| p <= l)
            && classified <= u32::from(core_limit)
    }
}

impl RunMetadata {
    pub fn validate(&self) -> Result<(), &'static str> {
        if [
            self.composites.len(),
            self.agents.len(),
            self.skills.len(),
            self.modules.len(),
            self.models.len(),
        ]
        .into_iter()
        .any(|n| n > MAX_ITEMS)
        {
            return Err("too many launch metadata entries");
        }
        if !digest(&self.frozen_execution_sha256)
            || self.workflow.iter().chain(&self.composites).any(|c| {
                !c.id.as_deref().is_none_or(identity)
                    || !digest(&c.source_sha256)
                    || !digest(&c.execution_sha256)
            })
            || self
                .agents
                .iter()
                .chain(&self.skills)
                .any(|r| !r.id.as_deref().is_none_or(identity) || !digest(&r.sha256))
        {
            return Err("invalid launch definition");
        }
        if [&self.bruk_version, &self.bruk_build, &self.runtime_version]
            .into_iter()
            .flatten()
            .any(|s| !token(s))
            || self.modules.iter().any(|m| {
                !m.id.as_deref().is_none_or(token) || !m.version.as_deref().is_none_or(token)
            })
            || self.models.iter().any(|m| {
                !m.step_id.as_deref().is_none_or(identity)
                    || !m.provider.as_deref().is_none_or(token)
                    || !m.model.as_deref().is_none_or(model)
            })
            || self.settings.as_ref().is_some_and(|s| {
                s.max_parallel_steps == Some(0)
                    || s.max_concurrent_subagents == Some(0)
                    || s.step_timeout_seconds == Some(0)
            })
        {
            return Err("invalid launch configuration");
        }
        if self.repository.as_ref().is_some_and(|r| {
            r.base_commit
                .as_ref()
                .is_some_and(|id| !valid_id(id, 40) && !valid_id(id, 64))
                || !digest(&r.snapshot_sha256)
                || (r.dirty == Some(false) && r.snapshot_sha256.is_some())
        }) {
            return Err("invalid launch repository state");
        }
        if self.system.as_ref().is_some_and(|s| !s.valid())
            || self.conditions.as_ref().is_some_and(|c| !c.valid())
        {
            return Err("invalid launch machine readings");
        }
        super::byte_limit(self)
    }
}
