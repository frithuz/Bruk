//! Sample only named system facts. Do not collect an environment, host
//! identity, complete system report or serial number.
use factory_workflows::events::{Conditions, RunMetadata, System};

pub(super) fn conditions(observed_ns: u64) -> Conditions {
    let mut data = Conditions {
        observed_ns,
        installed_bytes: None,
        available_bytes: None,
        memory_pressure: None,
        thermal_state: None,
        low_power_mode: None,
        power_source: None,
    };
    #[cfg(target_os = "macos")]
    mac::sample(&mut data);
    #[cfg(target_os = "linux")]
    linux::sample(&mut data);
    if data
        .installed_bytes
        .zip(data.available_bytes)
        .is_some_and(|(total, available)| available > total)
    {
        data.available_bytes = None;
    }
    data
}

// Keep platform services off the coordinator. A slow or unavailable
// hardware query cannot prevent a chart from starting.
pub(super) fn launch(snapshot: &mut RunMetadata, now: u64) {
    sample_launch(snapshot, move || {
        let data = system();
        let conditions = conditions(now);
        #[cfg(target_os = "macos")]
        let conditions = Conditions {
            power_source: mac::power_source(),
            ..conditions
        };
        (data, conditions)
    });
}

fn sample_launch(
    snapshot: &mut RunMetadata,
    sample: impl FnOnce() -> (Option<System>, Conditions) + Send + 'static,
) {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    if std::thread::Builder::new()
        .name("workflow-launch".into())
        .spawn(move || {
            let _ = tx.send(sample());
        })
        .is_ok()
        && let Ok((system, conditions)) = rx.recv_timeout(std::time::Duration::from_millis(200))
    {
        snapshot.system = system;
        snapshot.conditions = Some(conditions);
    }
    snapshot.partial |= snapshot.system.as_ref().is_none_or(|s| {
        s.os_name.is_none()
            || s.os_version.is_none()
            || s.os_build.is_none()
            || s.hardware_model.is_none()
            || s.cpu_model.is_none()
            || s.physical_cores.is_none()
            || s.logical_cores.is_none()
            || s.performance_cores.is_none()
            || s.efficiency_cores.is_none()
            || s.gpu_model.is_none()
            || s.gpu_cores.is_none()
    }) || snapshot.conditions.as_ref().is_none_or(|c| {
        c.available_bytes.is_none()
            || c.installed_bytes.is_none()
            || c.memory_pressure.is_none()
            || c.power_source.is_none()
            || c.thermal_state.is_none()
            || c.low_power_mode.is_none()
    });
}

fn system() -> Option<System> {
    let mut data = System {
        os_name: Some(std::env::consts::OS.into()),
        architecture: Some(std::env::consts::ARCH.into()),
        logical_cores: std::thread::available_parallelism()
            .ok()
            .and_then(|n| n.get().try_into().ok()),
        ..Default::default()
    };
    #[cfg(target_os = "macos")]
    mac::system(&mut data);
    #[cfg(target_os = "linux")]
    linux::system(&mut data);
    let snapshot = RunMetadata {
        system: Some(data),
        ..Default::default()
    };
    snapshot.validate().ok()?;
    snapshot.system
}

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use factory_workflows::events::{MemoryPressure, PowerSource, ThermalState};
    use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString};
    use objc2_foundation::{NSProcessInfo, NSProcessInfoThermalState as Thermal};
    use objc2_io_kit::{
        IOObjectRelease, IOPSCopyPowerSourcesInfo, IOPSGetProvidingPowerSourceType,
        IORegistryEntryCreateCFProperty, IOServiceGetMatchingService, IOServiceMatching,
        kIOMainPortDefault,
    };
    use std::ffi::CStr;

    fn read(name: &CStr) -> Option<Vec<u8>> {
        let mut bytes = vec![0u8; 128];
        let mut len = bytes.len();
        // SAFETY: the caller supplies a static NUL-terminated key. The
        // output length is initialized to the size of this writable buffer.
        let result = unsafe {
            libc::sysctlbyname(
                name.as_ptr(),
                bytes.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if result != 0 || len > bytes.len() {
            return None;
        }
        bytes.truncate(len);
        Some(bytes)
    }

    fn text(name: &CStr) -> Option<String> {
        let bytes = read(name)?;
        let value = CStr::from_bytes_until_nul(&bytes)
            .ok()?
            .to_str()
            .ok()?
            .trim();
        (!value.is_empty()).then(|| value.into())
    }

    fn int(name: &CStr) -> Option<u32> {
        Some(u32::from_ne_bytes(read(name)?.try_into().ok()?))
    }

    pub(super) fn system(data: &mut System) {
        data.os_version = text(c"kern.osproductversion");
        data.os_build = text(c"kern.osversion");
        data.hardware_model = text(c"hw.model");
        gpu(data);
        data.cpu_model = text(c"machdep.cpu.brand_string");
        let count = |key| {
            int(key)
                .and_then(|n| u16::try_from(n).ok())
                .filter(|n| *n > 0)
        };
        data.logical_cores = count(c"hw.logicalcpu");
        data.physical_cores = count(c"hw.physicalcpu");
        if int(c"hw.nperflevels") == Some(2) {
            data.performance_cores = count(c"hw.perflevel0.physicalcpu");
            data.efficiency_cores = count(c"hw.perflevel1.physicalcpu");
        }
    }

    pub(super) fn power_source() -> Option<PowerSource> {
        let snapshot = IOPSCopyPowerSourcesInfo()?;
        // SAFETY: the live snapshot comes from IOPSCopyPowerSourcesInfo.
        let source = unsafe { IOPSGetProvidingPowerSourceType(Some(&snapshot)) }?;
        match source.to_string().as_str() {
            "AC Power" => Some(PowerSource::Ac),
            "Battery Power" => Some(PowerSource::Battery),
            "UPS Power" => Some(PowerSource::Ups),
            _ => None,
        }
    }

    fn gpu(data: &mut System) {
        // SAFETY: the name is NUL terminated. The matching service consumes
        // the mutable dictionary as a plain CFDictionary.
        let device = unsafe {
            let Some(query) = IOServiceMatching(c"IOAccelerator".as_ptr()) else {
                return;
            };
            IOServiceGetMatchingService(
                kIOMainPortDefault,
                Some(CFRetained::cast_unchecked::<CFDictionary>(query)),
            )
        };
        if device == 0 {
            return;
        }
        // Read exactly these two properties, never all device attributes.
        let read = |key| {
            // SAFETY: the device and key are both alive for the call.
            unsafe {
                IORegistryEntryCreateCFProperty(device, Some(&CFString::from_str(key)), None, 0)
            }
        };
        let model = read("model");
        let cores = read("gpu-core-count");
        IOObjectRelease(device);
        data.gpu_model = model.and_then(|v| v.downcast_ref::<CFString>().map(ToString::to_string));
        data.gpu_cores = cores
            .and_then(|v| v.downcast_ref::<CFNumber>()?.as_i32()?.try_into().ok())
            .filter(|n| *n > 0);
    }

    #[allow(deprecated)] // libc still exposes the Mach host API used here.
    fn available() -> Option<i64> {
        unsafe extern "C" {
            fn mach_port_deallocate(
                task: libc::mach_port_t,
                name: libc::mach_port_t,
            ) -> libc::kern_return_t;
        }
        // SAFETY: Mach writes at most HOST_VM_INFO64_COUNT integer words
        // into its matching structure. Release the acquired host send right.
        unsafe {
            let host = libc::mach_host_self();
            let mut info: libc::vm_statistics64 = std::mem::zeroed();
            let mut count = libc::HOST_VM_INFO64_COUNT;
            let result = libc::host_statistics64(
                host,
                libc::HOST_VM_INFO64,
                (&raw mut info).cast(),
                &mut count,
            );
            mach_port_deallocate(libc::mach_task_self(), host);
            let page = libc::sysconf(libc::_SC_PAGESIZE);
            if result != libc::KERN_SUCCESS || page <= 0 || count < 3 {
                return None;
            }
            (i64::from(info.free_count) + i64::from(info.inactive_count)).checked_mul(page)
        }
    }

    pub(super) fn sample(data: &mut Conditions) {
        let process = NSProcessInfo::processInfo();
        data.installed_bytes = i64::try_from(process.physicalMemory())
            .ok()
            .filter(|n| *n > 0);
        data.available_bytes = available();
        data.memory_pressure = match int(c"kern.memorystatus_vm_pressure_level") {
            Some(1) => Some(MemoryPressure::Normal),
            Some(2) => Some(MemoryPressure::Warning),
            Some(4) => Some(MemoryPressure::Critical),
            _ => None,
        };
        data.low_power_mode = Some(process.isLowPowerModeEnabled());
        data.thermal_state = match process.thermalState() {
            Thermal::Nominal => Some(ThermalState::Nominal),
            Thermal::Fair => Some(ThermalState::Fair),
            Thermal::Serious => Some(ThermalState::Serious),
            Thermal::Critical => Some(ThermalState::Critical),
            _ => None,
        };
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::io::Read;

    fn read(path: &str) -> Option<String> {
        let mut text = String::new();
        std::fs::File::open(path)
            .ok()?
            .take(1024 * 1024)
            .read_to_string(&mut text)
            .ok()?;
        Some(text)
    }

    pub(super) fn system(data: &mut System) {
        data.os_version = read("/etc/os-release").and_then(|text| {
            text.lines().find_map(|s| {
                s.strip_prefix("VERSION_ID=")
                    .map(|v| v.trim_matches('"').to_owned())
            })
        });
        data.os_build = read("/proc/sys/kernel/osrelease").map(|s| s.trim().into());
        if let Some(cpu) = read("/proc/cpuinfo") {
            let field = |name: &str| {
                cpu.lines()
                    .filter_map(|s| s.split_once(':'))
                    .find_map(|(k, v)| (k.trim() == name).then(|| v.trim().to_owned()))
            };
            data.cpu_model =
                field("model name").map(|s| s.split('@').next().unwrap_or_default().trim().into());
            let cores: std::collections::BTreeSet<_> = cpu
                .split("\n\n")
                .filter_map(|block| {
                    let number = |label: &str| {
                        block
                            .lines()
                            .filter_map(|s| s.split_once(':'))
                            .find_map(|(k, v)| {
                                (k.trim() == label)
                                    .then(|| v.trim().parse::<u32>().ok())
                                    .flatten()
                            })
                    };
                    Some((number("physical id")?, number("core id")?))
                })
                .collect();
            data.logical_cores = cpu
                .lines()
                .filter(|line| line.starts_with("processor"))
                .count()
                .try_into()
                .ok()
                .filter(|n| *n > 0);
            data.physical_cores = cores.len().try_into().ok().filter(|n| *n > 0);
        }
    }

    pub(super) fn sample(data: &mut Conditions) {
        if let Some(memory) = read("/proc/meminfo") {
            let bytes = |key: &str| {
                let line = memory.lines().find_map(|s| s.strip_prefix(key))?;
                line.strip_suffix(" kB")?
                    .trim()
                    .parse::<i64>()
                    .ok()?
                    .checked_mul(1024)
            };
            data.installed_bytes = bytes("MemTotal:").filter(|n| *n > 0);
            data.available_bytes = bytes("MemAvailable:").filter(|n| *n >= 0);
        }
    }
}

#[cfg(test)]
#[test]
fn unavailable_hardware_preserves_a_valid_partial_snapshot() {
    let mut snapshot = RunMetadata {
        runtime_version: Some("8.0.1".into()),
        ..Default::default()
    };
    sample_launch(&mut snapshot, || {
        (
            None,
            Conditions {
                observed_ns: 123,
                installed_bytes: None,
                available_bytes: None,
                memory_pressure: None,
                thermal_state: None,
                low_power_mode: None,
                power_source: None,
            },
        )
    });
    assert!(snapshot.partial);
    assert!(snapshot.system.is_none());
    assert_eq!(snapshot.conditions.as_ref().unwrap().observed_ns, 123);
    assert_eq!(snapshot.runtime_version.as_deref(), Some("8.0.1"));
    snapshot.validate().unwrap();
}
