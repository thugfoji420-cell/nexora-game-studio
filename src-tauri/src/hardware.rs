use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub const HARDWARE_SCHEMA_VERSION: u32 = 1;
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_PROBE_OUTPUT: usize = 256 * 1024;
const MIB: u64 = 1024 * 1024;

/// How long a snapshot may serve IPC reads before it is probed again. Hardware
/// does not change between two page loads; re-running a ~1.5 s PowerShell
/// probe on every read made the UI wait for facts it already had.
pub const HARDWARE_REFRESH_INTERVAL: Duration = Duration::from_secs(60);

/// Environment variable carrying the active project path into the PowerShell
/// probe.
///
/// It is deliberately NOT a trailing positional argument: with `-Command`,
/// PowerShell re-parses every argument after the script into the pipeline, so
/// `ConvertTo-Json` received the path as a stray positional parameter and the
/// whole probe exited non-zero — leaving CPU/RAM reading "Unknown" whenever a
/// project was open. An environment variable cannot be re-parsed.
pub const PROJECT_PATH_ENV: &str = "NEXORA_HARDWARE_PROJECT";

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    High,
    Medium,
    Low,
    Unknown,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuSnapshot {
    pub name: String,
    pub vendor: String,
    pub vram_total_mib: Option<u64>,
    pub vram_used_mib: Option<u64>,
    pub vram_free_mib: Option<u64>,
    pub driver: Option<String>,
    pub source: String,
    pub confidence: Confidence,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HardwareSource {
    pub name: String,
    pub confidence: Confidence,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HardwareSnapshot {
    pub schema_version: u32,
    pub os: String,
    pub arch: String,
    pub cpu_model: String,
    pub cpu_logical_count: usize,
    pub cpu_physical_count: Option<u32>,
    pub ram_total_mib: Option<u64>,
    pub gpus: Vec<GpuSnapshot>,
    /// True when the last probe could actually enumerate GPUs — including a
    /// genuine zero-device answer. An empty `gpus` list with this false means
    /// "unknown", not "none", so a merge keeps the previous valid readings.
    /// Absent in older payloads (`false`), which is the conservative default.
    #[serde(default)]
    pub gpu_probe_confirmed: bool,
    pub active_project_disk_free_mib: Option<u64>,
    pub captured_at: DateTime<Utc>,
    pub sources: Vec<HardwareSource>,
    pub confidence: Confidence,
    /// Actionable probe failures for the UI. Empty when every probe answered.
    #[serde(default)]
    pub probe_errors: Vec<String>,
}

impl HardwareSnapshot {
    pub fn unknown() -> Self {
        Self {
            schema_version: HARDWARE_SCHEMA_VERSION,
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            cpu_model: "unknown".to_string(),
            cpu_logical_count: std::thread::available_parallelism()
                .map(usize::from)
                .unwrap_or(1),
            cpu_physical_count: None,
            ram_total_mib: None,
            gpus: Vec::new(),
            gpu_probe_confirmed: false,
            active_project_disk_free_mib: None,
            captured_at: Utc::now(),
            sources: vec![HardwareSource {
                name: "rust_std".to_string(),
                confidence: Confidence::Medium,
            }],
            confidence: Confidence::Unknown,
            probe_errors: Vec::new(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct CimSnapshot {
    os_caption: Option<String>,
    cpu_model: Option<String>,
    logical_count: Option<u64>,
    physical_count: Option<u64>,
    ram_bytes: Option<u64>,
    disk_free_bytes: Option<u64>,
    #[serde(default)]
    gpus: Vec<CimGpu>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct CimGpu {
    name: Option<String>,
    adapter_ram: Option<u64>,
    driver_version: Option<String>,
    video_processor: Option<String>,
}

const WINDOWS_PROBE_SCRIPT: &str = r#"
$ErrorActionPreference='Stop'
$projectPath=$env:NEXORA_HARDWARE_PROJECT
$cpu=@(Get-CimInstance Win32_Processor)
$cs=Get-CimInstance Win32_ComputerSystem
$os=Get-CimInstance Win32_OperatingSystem
$gpu=@(Get-CimInstance Win32_VideoController | ForEach-Object { [pscustomobject]@{ Name=$_.Name; AdapterRam=$_.AdapterRAM; DriverVersion=$_.DriverVersion; VideoProcessor=$_.VideoProcessor } })
$diskFree=$null
if ($projectPath) { $root=[System.IO.Path]::GetPathRoot($projectPath); if ($root) { $escaped=$root.Replace("'","''"); $disk=Get-CimInstance Win32_LogicalDisk -Filter "DeviceID='$($escaped.TrimEnd('\'))'"; if ($disk) { $diskFree=[uint64]$disk.FreeSpace } } }
[pscustomobject]@{ OsCaption=$os.Caption; CpuModel=($cpu | Select-Object -First 1).Name; LogicalCount=[uint64](($cpu | Measure-Object NumberOfLogicalProcessors -Sum).Sum); PhysicalCount=[uint64](($cpu | Measure-Object NumberOfCores -Sum).Sum); RamBytes=[uint64]$cs.TotalPhysicalMemory; DiskFreeBytes=$diskFree; Gpus=$gpu } | ConvertTo-Json -Depth 4 -Compress
"#;

fn windows_probe_args() -> [&'static str; 7] {
    [
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        WINDOWS_PROBE_SCRIPT,
    ]
}

fn probe_environment(project: Option<&Path>) -> Vec<(&'static str, String)> {
    match project {
        Some(path) => vec![(PROJECT_PATH_ENV, path.to_string_lossy().into_owned())],
        None => Vec::new(),
    }
}

pub fn detect(active_project: Option<&Path>) -> HardwareSnapshot {
    let mut snapshot = HardwareSnapshot::unknown();
    let mut gpu_probe_confirmed = false;
    if cfg!(windows) {
        let args = windows_probe_args();
        let environment = probe_environment(active_project);
        match run_bounded_with_env(
            "powershell.exe",
            &args,
            &environment,
            PROBE_TIMEOUT,
            MAX_PROBE_OUTPUT,
        ) {
            Ok(output) if output.status_success => match parse_cim(&output.stdout) {
                Ok(cim) => {
                    apply_cim(&mut snapshot, cim);
                    // A parsed CIM payload enumerated the adapters, so an empty
                    // Gpus array is a genuine "none" — not an unavailable probe.
                    gpu_probe_confirmed = true;
                }
                Err(error) => {
                    let detail = format!("Windows CIM probe returned unreadable JSON: {error}");
                    tracing::warn!(%detail, "hardware probe failed");
                    snapshot.probe_errors.push(detail);
                }
            },
            Ok(output) => {
                let detail = format!(
                    "Windows CIM probe exited with code {}: {}",
                    output
                        .status_code
                        .map(|code| code.to_string())
                        .unwrap_or_else(|| "unknown".to_string()),
                    describe_output(&output.stderr),
                );
                tracing::warn!(%detail, "hardware probe failed");
                snapshot.probe_errors.push(detail);
            }
            Err(error) => {
                let detail = format!("Windows CIM probe could not run: {error}");
                tracing::warn!(%detail, "hardware probe failed");
                snapshot.probe_errors.push(detail);
            }
        }

        // GPU detection is independent: it runs even when the CIM probe above
        // failed, so a CPU/RAM outage never hides a healthy NVIDIA card.
        let nvidia_args = [
            "--query-gpu=name,driver_version,memory.total,memory.used,memory.free",
            "--format=csv,noheader,nounits",
        ];
        match run_bounded(
            "nvidia-smi.exe",
            &nvidia_args,
            PROBE_TIMEOUT,
            MAX_PROBE_OUTPUT,
        ) {
            Ok(output) if output.status_success => match parse_nvidia_csv(&output.stdout) {
                Ok(gpus) if !gpus.is_empty() => {
                    merge_nvidia_readings(&mut snapshot.gpus, gpus);
                    snapshot.sources.push(HardwareSource {
                        name: "nvidia_smi".to_string(),
                        confidence: Confidence::High,
                    });
                    gpu_probe_confirmed = true;
                }
                // A successful run with no rows confirms zero NVIDIA devices.
                Ok(_) => gpu_probe_confirmed = true,
                Err(error) => {
                    let detail = format!("nvidia-smi output could not be parsed: {error}");
                    tracing::warn!(%detail, "hardware probe failed");
                    snapshot.probe_errors.push(detail);
                }
            },
            // A machine without an NVIDIA driver has no nvidia-smi: normal.
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                let detail = format!("nvidia-smi probe failed: {error}");
                tracing::warn!(%detail, "hardware probe failed");
                snapshot.probe_errors.push(detail);
            }
        }
    }
    snapshot.gpu_probe_confirmed = gpu_probe_confirmed;
    snapshot.captured_at = Utc::now();
    snapshot.confidence = aggregate_confidence(&snapshot);
    snapshot
}

fn describe_output(bytes: &[u8]) -> String {
    let text = decode_command_output(bytes);
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        "no error output".to_string()
    } else {
        collapsed.chars().take(300).collect()
    }
}

fn parse_cim(bytes: &[u8]) -> Result<CimSnapshot, String> {
    let text = decode_command_output(bytes);
    serde_json::from_str(text.trim()).map_err(|error| format!("invalid CIM JSON: {error}"))
}

fn apply_cim(snapshot: &mut HardwareSnapshot, cim: CimSnapshot) {
    if let Some(os) = cim.os_caption.filter(|value| !value.trim().is_empty()) {
        snapshot.os = os.trim().to_string();
    }
    if let Some(cpu) = cim.cpu_model.filter(|value| !value.trim().is_empty()) {
        snapshot.cpu_model = cpu.trim().to_string();
    }
    if let Some(logical) = cim
        .logical_count
        .and_then(|value| usize::try_from(value).ok())
        && logical > 0
    {
        snapshot.cpu_logical_count = logical;
    }
    snapshot.cpu_physical_count = cim
        .physical_count
        .filter(|value| *value > 0)
        .and_then(|value| u32::try_from(value).ok());
    snapshot.ram_total_mib = cim
        .ram_bytes
        .filter(|value| *value > 0)
        .map(|value| value / MIB);
    snapshot.active_project_disk_free_mib = cim
        .disk_free_bytes
        .filter(|value| *value > 0)
        .map(|value| value / MIB);
    snapshot.gpus = cim
        .gpus
        .into_iter()
        .filter_map(|gpu| {
            let name = gpu.name?.trim().to_string();
            if name.is_empty() {
                return None;
            }
            Some(GpuSnapshot {
                vendor: infer_vendor(&format!(
                    "{} {}",
                    name,
                    gpu.video_processor.unwrap_or_default()
                )),
                name,
                vram_total_mib: gpu
                    .adapter_ram
                    .filter(|value| *value > 0)
                    .map(|value| value / MIB),
                vram_used_mib: None,
                vram_free_mib: None,
                driver: gpu.driver_version.filter(|value| !value.trim().is_empty()),
                source: "windows_cim".to_string(),
                confidence: Confidence::Low,
            })
        })
        .collect();
    snapshot.sources.push(HardwareSource {
        name: "windows_cim".to_string(),
        confidence: Confidence::Medium,
    });
}

fn infer_vendor(value: &str) -> String {
    let lower = value.to_ascii_lowercase();
    if lower.contains("nvidia") {
        "nvidia"
    } else if lower.contains("amd") || lower.contains("radeon") || lower.contains("advanced micro")
    {
        "amd"
    } else if lower.contains("intel") {
        "intel"
    } else {
        "unknown"
    }
    .to_string()
}

/// Fold nvidia-smi readings into the CIM adapter list WITHOUT disturbing its
/// order. Each reading upgrades the next CIM-reported NVIDIA entry in place,
/// so the primary display adapter stays `gpus[0]` — the slot the hardware
/// panel shows. A retain+extend merge used to push the discrete card behind
/// the CPU's integrated graphics, leaving the real GPU invisible in the UI.
/// Readings beyond the CIM entries (extra NVIDIA cards) are appended.
fn merge_nvidia_readings(adapters: &mut Vec<GpuSnapshot>, readings: Vec<GpuSnapshot>) {
    for reading in readings {
        match adapters
            .iter_mut()
            .find(|gpu| gpu.vendor == "nvidia" && gpu.source == "windows_cim")
        {
            Some(slot) => *slot = reading,
            None => adapters.push(reading),
        }
    }
}

fn parse_nvidia_csv(bytes: &[u8]) -> Result<Vec<GpuSnapshot>, String> {
    let text = decode_command_output(bytes);
    let mut result = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let fields =
            parse_csv_line(line).map_err(|error| format!("NVIDIA row {}: {error}", index + 1))?;
        if fields.len() != 5 {
            return Err(format!(
                "NVIDIA row {} has {} fields",
                index + 1,
                fields.len()
            ));
        }
        let parse_mib = |value: &str| {
            value
                .trim()
                .parse::<u64>()
                .map_err(|_| format!("invalid memory value {value:?}"))
        };
        let total = parse_mib(&fields[2])?;
        let used = parse_mib(&fields[3])?;
        let free = parse_mib(&fields[4])?;
        if used.saturating_add(free) > total.saturating_add(64) {
            return Err("inconsistent NVIDIA memory values".to_string());
        }
        result.push(GpuSnapshot {
            name: fields[0].trim().to_string(),
            vendor: "nvidia".to_string(),
            vram_total_mib: Some(total),
            vram_used_mib: Some(used),
            vram_free_mib: Some(free),
            driver: Some(fields[1].trim().to_string()),
            source: "nvidia_smi".to_string(),
            confidence: Confidence::High,
        });
    }
    Ok(result)
}

fn parse_csv_line(line: &str) -> Result<Vec<String>, String> {
    let mut fields = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '"' if quoted && chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => fields.push(std::mem::take(&mut field)),
            _ => field.push(character),
        }
    }
    if quoted {
        return Err("unterminated quoted field".to_string());
    }
    fields.push(field);
    Ok(fields)
}

fn decode_command_output(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xff, 0xfe]) {
        let words: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        String::from_utf16_lossy(&words)
    } else {
        String::from_utf8_lossy(bytes)
            .trim_start_matches('\u{feff}')
            .to_string()
    }
}

fn aggregate_confidence(snapshot: &HardwareSnapshot) -> Confidence {
    if snapshot.cpu_model == "unknown" && snapshot.ram_total_mib.is_none() {
        Confidence::Unknown
    } else if snapshot.ram_total_mib.is_some() && snapshot.cpu_model != "unknown" {
        Confidence::High
    } else {
        Confidence::Medium
    }
}

struct ProcessOutput {
    status_success: bool,
    status_code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn run_bounded(
    executable: &str,
    args: &[&str],
    timeout: Duration,
    max_output: usize,
) -> io::Result<ProcessOutput> {
    run_bounded_with_env(executable, args, &[], timeout, max_output)
}

fn run_bounded_with_env(
    executable: &str,
    args: &[&str],
    environment: &[(&str, String)],
    timeout: Duration,
    max_output: usize,
) -> io::Result<ProcessOutput> {
    let mut command = Command::new(executable);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in environment {
        command.env(key, value);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command.spawn()?;
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let stdout_reader = thread::spawn(move || read_bounded(stdout, max_output));
    let stderr_reader = thread::spawn(move || read_bounded(stderr, max_output));
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "hardware probe timed out",
            ));
        }
        thread::sleep(Duration::from_millis(20));
    };
    let stdout = stdout_reader
        .join()
        .map_err(|_| io::Error::other("hardware probe stdout reader panicked"))??;
    let stderr = stderr_reader
        .join()
        .map_err(|_| io::Error::other("hardware probe stderr reader panicked"))??;
    Ok(ProcessOutput {
        status_success: status.success(),
        status_code: status.code(),
        stdout,
        stderr,
    })
}

/// Fold a fresh probe into the previous snapshot without letting a partial
/// failure erase machine facts that were already known.
///
/// GPU data merges independently of the CPU/RAM probe: a CIM failure never
/// clears an nvidia-smi reading. Project disk space is carried over only for a
/// refresh of the *same* project, so switching projects cannot report the
/// previous project's free space.
pub fn merge(
    previous: &HardwareSnapshot,
    fresh: HardwareSnapshot,
    same_project: bool,
) -> HardwareSnapshot {
    let mut merged = fresh;
    if (merged.cpu_model.trim().is_empty() || merged.cpu_model == "unknown")
        && previous.cpu_model != "unknown"
        && !previous.cpu_model.trim().is_empty()
    {
        merged.cpu_model = previous.cpu_model.clone();
    }
    if merged.cpu_physical_count.is_none() {
        merged.cpu_physical_count = previous.cpu_physical_count;
    }
    if merged.ram_total_mib.is_none() {
        merged.ram_total_mib = previous.ram_total_mib;
    }
    // GPU provenance, never emptiness alone: a probe that completed and
    // returned zero devices is authoritative and clears stale entries; only an
    // unavailable probe preserves the previous list. CPU/RAM/disk failures are
    // independent and cannot erase a confirmed or carried GPU list.
    if merged.gpus.is_empty() && !merged.gpu_probe_confirmed {
        merged.gpus = previous.gpus.clone();
    }
    if same_project && merged.active_project_disk_free_mib.is_none() {
        merged.active_project_disk_free_mib = previous.active_project_disk_free_mib;
    }
    for source in &previous.sources {
        if !merged
            .sources
            .iter()
            .any(|existing| existing.name == source.name)
        {
            merged.sources.push(source.clone());
        }
    }
    merged.confidence = aggregate_confidence(&merged);
    merged
}

/// Cached hardware snapshot keyed by the active project root.
///
/// Hardware is machine-level, so a snapshot can serve reads for
/// [`HARDWARE_REFRESH_INTERVAL`] without re-probing. The key is the project
/// root because disk-free is project-specific: a different root forces a fresh
/// probe instead of returning another project's disk figure.
pub struct HardwareCache {
    snapshot: HardwareSnapshot,
    project_root: Option<PathBuf>,
    refreshed_at: Instant,
}

impl HardwareCache {
    pub fn new(snapshot: HardwareSnapshot, project_root: Option<PathBuf>) -> Self {
        Self {
            snapshot,
            project_root,
            refreshed_at: Instant::now(),
        }
    }

    /// Snapshot for `project`, probing only when the cache is cold, expired or
    /// held for a different project.
    pub fn current(&mut self, project: Option<&Path>) -> HardwareSnapshot {
        self.current_at(project, Instant::now(), detect)
    }

    fn current_at<F>(&mut self, project: Option<&Path>, now: Instant, probe: F) -> HardwareSnapshot
    where
        F: FnOnce(Option<&Path>) -> HardwareSnapshot,
    {
        let same_project = self.project_root.as_deref() == project;
        if same_project
            && now.saturating_duration_since(self.refreshed_at) < HARDWARE_REFRESH_INTERVAL
        {
            return self.snapshot.clone();
        }
        self.probe_and_store(project, now, same_project, probe)
    }

    /// Force a probe, regardless of the cache window (explicit Refresh).
    pub fn refresh(&mut self, project: Option<&Path>) -> HardwareSnapshot {
        self.refresh_at(project, Instant::now(), detect)
    }

    fn refresh_at<F>(&mut self, project: Option<&Path>, now: Instant, probe: F) -> HardwareSnapshot
    where
        F: FnOnce(Option<&Path>) -> HardwareSnapshot,
    {
        let same_project = self.project_root.as_deref() == project;
        self.probe_and_store(project, now, same_project, probe)
    }

    fn probe_and_store<F>(
        &mut self,
        project: Option<&Path>,
        now: Instant,
        same_project: bool,
        probe: F,
    ) -> HardwareSnapshot
    where
        F: FnOnce(Option<&Path>) -> HardwareSnapshot,
    {
        let fresh = probe(project);
        // A failed probe must not erase known machine facts, and a project
        // switch must not keep the old project's disk figure.
        let merged = merge(&self.snapshot, fresh, same_project);
        self.snapshot = merged.clone();
        self.project_root = project.map(Path::to_path_buf);
        self.refreshed_at = now;
        merged
    }

    /// Forget the project-specific part of the cache (project closed).
    pub fn clear_project(&mut self) {
        self.snapshot.active_project_disk_free_mib = None;
        self.project_root = None;
    }
}

fn read_bounded(reader: impl Read, max_output: usize) -> io::Result<Vec<u8>> {
    let mut output = Vec::new();
    reader
        .take((max_output + 1) as u64)
        .read_to_end(&mut output)?;
    if output.len() > max_output {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "hardware probe output exceeded limit",
        ));
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CIM: &str = r#"{"OsCaption":"Microsoft Windows 11 Pro","CpuModel":"Fixture CPU","LogicalCount":16,"PhysicalCount":8,"RamBytes":17179869184,"DiskFreeBytes":107374182400,"Gpus":[{"Name":"Intel UHD","AdapterRam":1073741824,"DriverVersion":"1.2","VideoProcessor":"Intel"}]}"#;

    #[test]
    fn cim_fixture_parses_cpu_ram_gpu_and_disk() {
        let mut snapshot = HardwareSnapshot::unknown();
        apply_cim(&mut snapshot, parse_cim(CIM.as_bytes()).unwrap());
        assert_eq!(snapshot.cpu_model, "Fixture CPU");
        assert_eq!(snapshot.cpu_logical_count, 16);
        assert_eq!(snapshot.cpu_physical_count, Some(8));
        assert_eq!(snapshot.ram_total_mib, Some(16_384));
        assert_eq!(snapshot.active_project_disk_free_mib, Some(102_400));
        assert_eq!(snapshot.gpus[0].vendor, "intel");
    }

    #[test]
    fn cim_unknowns_are_preserved() {
        let mut snapshot = HardwareSnapshot::unknown();
        apply_cim(&mut snapshot, parse_cim(br#"{"Gpus":[]}"#).unwrap());
        assert_eq!(snapshot.cpu_model, "unknown");
        assert_eq!(snapshot.ram_total_mib, None);
        assert_eq!(snapshot.cpu_physical_count, None);
    }

    #[test]
    fn nvidia_readings_upgrade_in_place_and_keep_adapter_order() {
        let mut snapshot = HardwareSnapshot::unknown();
        apply_cim(
            &mut snapshot,
            parse_cim(
                br#"{"Gpus":[{"Name":"NVIDIA GeForce RTX 3050","AdapterRam":4293918720,"DriverVersion":"1.0","VideoProcessor":"NVIDIA"},{"Name":"Intel UHD","AdapterRam":134217728,"DriverVersion":"2.0","VideoProcessor":"Intel"}]}"#,
            )
            .unwrap(),
        );
        assert_eq!(snapshot.gpus[0].vendor, "nvidia");
        merge_nvidia_readings(
            &mut snapshot.gpus,
            parse_nvidia_csv(b"NVIDIA GeForce RTX 3050, 617.42, 4096, 0, 3962\n").unwrap(),
        );
        // The discrete card must keep the primary slot, upgraded in place
        // with the High-confidence nvidia-smi reading.
        assert_eq!(snapshot.gpus.len(), 2);
        assert_eq!(snapshot.gpus[0].name, "NVIDIA GeForce RTX 3050");
        assert_eq!(snapshot.gpus[0].source, "nvidia_smi");
        assert_eq!(snapshot.gpus[0].confidence, Confidence::High);
        assert_eq!(snapshot.gpus[0].vram_total_mib, Some(4_096));
        assert_eq!(snapshot.gpus[0].vram_free_mib, Some(3_962));
        assert_eq!(snapshot.gpus[1].name, "Intel UHD");
        assert_eq!(snapshot.gpus[1].source, "windows_cim");
    }

    #[test]
    fn nvidia_readings_without_cim_entries_are_appended() {
        let mut adapters = vec![GpuSnapshot {
            name: "Intel UHD".to_string(),
            vendor: "intel".to_string(),
            vram_total_mib: Some(128),
            vram_used_mib: None,
            vram_free_mib: None,
            driver: None,
            source: "windows_cim".to_string(),
            confidence: Confidence::Low,
        }];
        merge_nvidia_readings(
            &mut adapters,
            parse_nvidia_csv(b"NVIDIA RTX, 1.0, 8192, 0, 8000\n").unwrap(),
        );
        assert_eq!(adapters.len(), 2);
        assert_eq!(adapters[0].vendor, "intel");
        assert_eq!(adapters[1].vendor, "nvidia");
        assert_eq!(adapters[1].source, "nvidia_smi");
    }

    #[test]
    fn nvidia_fixture_parses_quoted_name() {
        let gpus = parse_nvidia_csv(b"\"NVIDIA RTX, Pro\", 555.1, 24576, 1024, 23552\n").unwrap();
        assert_eq!(gpus[0].name, "NVIDIA RTX, Pro");
        assert_eq!(gpus[0].vram_free_mib, Some(23_552));
        assert_eq!(gpus[0].confidence, Confidence::High);
    }

    #[test]
    fn nvidia_fixture_rejects_bad_rows() {
        assert!(parse_nvidia_csv(b"GPU, driver, nope, 1, 2").is_err());
        assert!(parse_nvidia_csv(b"GPU, driver, 10, 100, 100").is_err());
        assert!(parse_nvidia_csv(b"\"GPU, driver, 10, 1, 9").is_err());
    }

    #[test]
    fn snapshot_schema_and_unknown_serialization() {
        let value = serde_json::to_value(HardwareSnapshot::unknown()).unwrap();
        assert_eq!(value["schemaVersion"], HARDWARE_SCHEMA_VERSION);
        assert!(value["ramTotalMib"].is_null());
        assert!(value["gpus"].as_array().unwrap().is_empty());
        // The Providers page reads this camelCase field for its diagnostic.
        assert_eq!(value["probeErrors"], serde_json::json!([]));
        // Conservative default: an absent/unknown GPU answer is not "none".
        assert_eq!(value["gpuProbeConfirmed"], serde_json::json!(false));
        assert!(value["capturedAt"].is_string());
    }

    #[test]
    fn utf16_powershell_output_decodes() {
        let mut bytes = vec![0xff, 0xfe];
        for word in "{\"Gpus\":[]}".encode_utf16() {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        assert!(parse_cim(&bytes).is_ok());
    }

    #[test]
    fn vendor_inference_is_defensive() {
        assert_eq!(infer_vendor("AMD Radeon"), "amd");
        assert_eq!(infer_vendor("Mystery GPU"), "unknown");
    }

    fn gpu(name: &str) -> GpuSnapshot {
        GpuSnapshot {
            name: name.to_string(),
            vendor: "nvidia".to_string(),
            vram_total_mib: Some(4_096),
            vram_used_mib: Some(0),
            vram_free_mib: Some(4_096),
            driver: Some("1.0".to_string()),
            source: "nvidia_smi".to_string(),
            confidence: Confidence::High,
        }
    }

    fn snapshot_with(
        cpu: &str,
        ram_mib: Option<u64>,
        disk_mib: Option<u64>,
        gpus: Vec<GpuSnapshot>,
    ) -> HardwareSnapshot {
        let mut snapshot = HardwareSnapshot::unknown();
        snapshot.cpu_model = cpu.to_string();
        snapshot.ram_total_mib = ram_mib;
        snapshot.active_project_disk_free_mib = disk_mib;
        snapshot.gpus = gpus;
        snapshot.confidence = aggregate_confidence(&snapshot);
        snapshot
    }

    #[test]
    fn project_path_reaches_the_probe_through_the_environment_only() {
        let args = windows_probe_args();
        // Seven fixed arguments: the project path is NOT one of them.
        assert_eq!(args.len(), 7);
        assert!(args.iter().all(|arg| !arg.contains("Mak Tech")));
        assert!(WINDOWS_PROBE_SCRIPT.contains("$env:NEXORA_HARDWARE_PROJECT"));
        assert!(!WINDOWS_PROBE_SCRIPT.contains("$args[0]"));
    }

    #[test]
    fn project_paths_with_and_without_spaces_survive_unchanged() {
        let spaced = Path::new(r"C:\Users\Mak Tech\nexora-game-studio");
        let plain = Path::new(r"C:\AI\projects\demo");
        assert_eq!(
            probe_environment(Some(spaced)),
            vec![(PROJECT_PATH_ENV, spaced.to_string_lossy().into_owned())]
        );
        assert_eq!(
            probe_environment(Some(plain)),
            vec![(PROJECT_PATH_ENV, plain.to_string_lossy().into_owned())]
        );
        assert!(probe_environment(None).is_empty());
    }

    #[test]
    fn repeated_reads_reuse_the_snapshot_without_reprobing() {
        let base = snapshot_with("Fixture CPU", Some(16_384), Some(100_000), vec![gpu("RTX")]);
        let mut cache = HardwareCache::new(base, Some(PathBuf::from(r"C:\project")));
        let started = Instant::now();
        let project = Path::new(r"C:\project");
        let mut probes = 0;
        for step in 0..5 {
            let _ = cache.current_at(Some(project), started + Duration::from_secs(step), |_| {
                probes += 1;
                snapshot_with("Other CPU", Some(1), None, Vec::new())
            });
        }
        assert_eq!(probes, 0, "cached reads must not run the probe");
    }

    #[test]
    fn the_cache_reprobes_after_the_refresh_window() {
        let base = snapshot_with("Fixture CPU", Some(16_384), None, Vec::new());
        let project = PathBuf::from(r"C:\project");
        let mut cache = HardwareCache::new(base, Some(project.clone()));
        let started = Instant::now();
        let mut probes = 0;
        let fresh = cache.current_at(
            Some(project.as_path()),
            started + HARDWARE_REFRESH_INTERVAL + Duration::from_secs(1),
            |_| {
                probes += 1;
                snapshot_with("Fixture CPU", Some(32_768), None, Vec::new())
            },
        );
        assert_eq!(probes, 1, "an expired snapshot is re-probed once");
        assert_eq!(fresh.ram_total_mib, Some(32_768));
    }

    #[test]
    fn a_failed_refresh_keeps_the_previous_valid_hardware() {
        let previous = snapshot_with("Fixture CPU", Some(16_384), Some(100_000), vec![gpu("RTX")]);
        let project = PathBuf::from(r"C:\project");
        let mut cache = HardwareCache::new(previous, Some(project.clone()));
        let mut failed = HardwareSnapshot::unknown();
        failed
            .probe_errors
            .push("Windows CIM probe exited with code 1: boom".to_string());
        let merged = cache.refresh_at(Some(project.as_path()), Instant::now(), move |_| failed);
        assert_eq!(merged.cpu_model, "Fixture CPU");
        assert_eq!(merged.ram_total_mib, Some(16_384));
        assert_eq!(merged.active_project_disk_free_mib, Some(100_000));
        assert_eq!(merged.gpus.len(), 1);
        // The failure is still reported, never swallowed.
        assert_eq!(merged.probe_errors.len(), 1);
    }

    #[test]
    fn switching_projects_invalidates_the_cache_and_drops_stale_disk() {
        let base = snapshot_with("Fixture CPU", Some(16_384), Some(100_000), Vec::new());
        let project_a = PathBuf::from(r"C:\project-a");
        let project_b = Path::new(r"C:\project-b");
        let mut cache = HardwareCache::new(base, Some(project_a.clone()));
        let started = Instant::now();
        let mut probes = 0;
        let switched = cache.current_at(
            Some(project_b),
            started + Duration::from_secs(1),
            |project| {
                probes += 1;
                assert_eq!(project, Some(project_b));
                snapshot_with("Fixture CPU", Some(16_384), None, Vec::new())
            },
        );
        assert_eq!(probes, 1, "a different project must force a probe");
        assert_eq!(
            switched.active_project_disk_free_mib, None,
            "the previous project's disk figure must not leak"
        );
        // Returning to A is itself a switch and re-probes as well.
        let back = cache.current_at(
            Some(project_a.as_path()),
            started + Duration::from_secs(2),
            |_| {
                probes += 1;
                snapshot_with("Fixture CPU", Some(16_384), Some(100_000), Vec::new())
            },
        );
        assert_eq!(probes, 2);
        assert_eq!(back.active_project_disk_free_mib, Some(100_000));
    }

    #[test]
    fn gpu_survives_a_cpu_ram_probe_failure() {
        // CIM failed: CPU/RAM unknown, but nvidia-smi still answered.
        let previous = snapshot_with("Fixture CPU", Some(16_384), None, Vec::new());
        let mut failed_cim = HardwareSnapshot::unknown();
        failed_cim.gpus = vec![gpu("NVIDIA RTX 3050")];
        failed_cim.probe_errors.push("CIM unavailable".to_string());
        let merged = merge(&previous, failed_cim, true);
        assert_eq!(merged.gpus.len(), 1);
        assert_eq!(merged.gpus[0].name, "NVIDIA RTX 3050");
        assert_eq!(merged.cpu_model, "Fixture CPU");

        // The reverse: CPU/RAM fine, GPU probe produced nothing this time.
        let previous = snapshot_with("Fixture CPU", Some(16_384), None, vec![gpu("RTX")]);
        let mut no_gpu = HardwareSnapshot::unknown();
        no_gpu.cpu_model = "Fixture CPU".to_string();
        no_gpu.ram_total_mib = Some(16_384);
        no_gpu.probe_errors.push("nvidia-smi timeout".to_string());
        let merged = merge(&previous, no_gpu, true);
        assert_eq!(merged.gpus.len(), 1);
        assert_eq!(merged.ram_total_mib, Some(16_384));
    }

    #[test]
    fn a_successful_probe_replaces_stale_values() {
        let previous = snapshot_with("Old CPU", Some(8_192), None, Vec::new());
        let fresh = snapshot_with("New CPU", Some(32_768), None, Vec::new());
        let merged = merge(&previous, fresh, true);
        assert_eq!(merged.cpu_model, "New CPU");
        assert_eq!(merged.ram_total_mib, Some(32_768));
        assert!(merged.probe_errors.is_empty());
    }

    fn confirmed(mut snapshot: HardwareSnapshot) -> HardwareSnapshot {
        snapshot.gpu_probe_confirmed = true;
        snapshot
    }

    #[test]
    fn a_confirmed_zero_gpu_probe_clears_stale_entries() {
        let previous = snapshot_with("Fixture CPU", Some(16_384), None, vec![gpu("RTX 3050")]);
        let fresh = confirmed(snapshot_with("Fixture CPU", Some(16_384), None, Vec::new()));
        let merged = merge(&previous, fresh, true);
        assert!(
            merged.gpus.is_empty(),
            "a probe that completed with zero devices is authoritative"
        );
        assert!(merged.gpu_probe_confirmed);
    }

    #[test]
    fn an_unavailable_gpu_probe_preserves_the_previous_list() {
        let previous = snapshot_with("Fixture CPU", Some(16_384), None, vec![gpu("RTX 3050")]);
        // Empty because the probe could not answer: the flag stays false.
        let unavailable = snapshot_with("Fixture CPU", Some(16_384), None, Vec::new());
        let merged = merge(&previous, unavailable, true);
        assert_eq!(merged.gpus.len(), 1);
        assert_eq!(merged.gpus[0].name, "RTX 3050");
        assert!(!merged.gpu_probe_confirmed);
    }

    #[test]
    fn a_failed_cpu_ram_probe_does_not_erase_valid_gpus() {
        let previous = snapshot_with("Fixture CPU", Some(16_384), None, vec![gpu("RTX 3050")]);
        let mut failed_cim = HardwareSnapshot::unknown();
        failed_cim
            .probe_errors
            .push("Windows CIM probe exited with code 1".to_string());
        let merged = merge(&previous, failed_cim, true);
        assert_eq!(merged.cpu_model, "Fixture CPU");
        assert_eq!(merged.ram_total_mib, Some(16_384));
        assert_eq!(merged.gpus.len(), 1);
        assert_eq!(merged.gpus[0].name, "RTX 3050");
    }

    #[test]
    fn a_confirmed_gpu_probe_replaces_the_previous_list() {
        let previous = snapshot_with("Fixture CPU", Some(16_384), None, vec![gpu("Old GPU")]);
        let fresh = confirmed(snapshot_with(
            "Fixture CPU",
            Some(16_384),
            None,
            vec![gpu("New GPU")],
        ));
        let merged = merge(&previous, fresh, true);
        assert_eq!(merged.gpus.len(), 1);
        assert_eq!(merged.gpus[0].name, "New GPU");
    }

    #[test]
    fn unrelated_probe_failures_do_not_change_the_merge_contract() {
        let previous = snapshot_with("Fixture CPU", Some(16_384), Some(100_000), vec![gpu("RTX")]);
        // CIM failed (CPU/RAM unknown) but the GPU probe itself completed with
        // zero devices: unrelated failures carry over, the GPU answer applies.
        let mut fresh = confirmed(HardwareSnapshot::unknown());
        fresh
            .probe_errors
            .push("Windows CIM probe exited with code 1: boom".to_string());
        let merged = merge(&previous, fresh, true);
        assert_eq!(merged.cpu_model, "Fixture CPU");
        assert_eq!(merged.ram_total_mib, Some(16_384));
        assert_eq!(merged.active_project_disk_free_mib, Some(100_000));
        assert!(merged.gpus.is_empty());
        assert_eq!(merged.probe_errors.len(), 1);
    }
}
