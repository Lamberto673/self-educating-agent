//! Hardware profiler: detect the accelerator + VRAM and map it to an Ollama VLM tier.
//!
//! Non-fatal by design — on a headless box with no GPU and no `nvidia-smi`, it degrades to the CPU
//! tier and returns a valid profile rather than erroring, so the daemon can still start.

use kennari_protocol::{GpuBackend, HardwareProfile};
use std::process::Command;

/// CPUs and integrated GPUs below 4 GB VRAM.
pub const TIER_CPU: &str = "cpu";
/// Entry laptops: GTX 1650 / RTX 3050 (4–7 GB).
pub const TIER_4B: &str = "4b";
/// Mainstream: RTX 3060 / 4060 / 4070 (8–15 GB).
pub const TIER_8B: &str = "8b";
/// High-VRAM workstations: RTX 3090 / 4090 / 5090 (16 GB+).
pub const TIER_32B: &str = "32b";

/// Map detected VRAM (MiB) to `(tier_label, ollama_model)`. Bands are fixed by the plan:
/// `< 4 GB` → 2b, `4–7 GB` → 4b, `8–15 GB` → 8b, `16 GB+` → 32b.
pub fn select_tier(vram_mb: u64) -> (&'static str, &'static str) {
    match vram_mb {
        0..=4095 => (TIER_CPU, "qwen3-vl:2b"),
        4096..=8191 => (TIER_4B, "qwen3-vl:4b"),
        8192..=16383 => (TIER_8B, "qwen3-vl:8b"),
        _ => (TIER_32B, "qwen3-vl:32b"),
    }
}

fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).to_string())
}

/// `nvidia-smi --query-gpu=name,memory.total --format=csv,noheader,nounits` → `(name, vram_mb)`.
fn nvidia() -> Option<(String, u64)> {
    let out = run(
        "nvidia-smi",
        &["--query-gpu=name,memory.total", "--format=csv,noheader,nounits"],
    )?;
    let first = out.lines().next()?.trim();
    let (name, mem) = first.rsplit_once(',')?;
    let vram = mem.trim().parse::<u64>().ok()?;
    Some((name.trim().to_string(), vram))
}

/// AMD ROCm/GCN via sysfs: `mem_info_vram_total` is reported in bytes.
fn amd() -> Option<(String, u64)> {
    for card in std::fs::read_dir("/sys/class/drm").ok()? {
        let card = card.ok()?.path();
        let vram = card.join("device/mem_info_vram_total");
        if let Ok(text) = std::fs::read_to_string(&vram) {
            if let Ok(bytes) = text.trim().parse::<u64>() {
                if bytes > 0 {
                    let name = std::fs::read_to_string(card.join("device/product_name"))
                        .ok()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "AMD GPU".to_string());
                    return Some((name, bytes / 1024 / 1024));
                }
            }
        }
    }
    None
}

/// Apple Silicon: unified memory (`sysctl -n hw.memsize`), treated as the accelerator budget.
fn apple() -> Option<(String, u64)> {
    let out = run("sysctl", &["-n", "hw.memsize"])?;
    let bytes = out.trim().parse::<u64>().ok()?;
    Some(("Apple Silicon (unified memory)".to_string(), bytes / 1024 / 1024))
}

/// Total system RAM in MiB via `sysinfo`.
pub fn system_ram_mb() -> u64 {
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    sys.total_memory() / 1024 / 1024
}

/// Probe the machine and build a `HardwareProfile`. `ollama`/`note` are placeholders the daemon
/// fills in after its reachability check.
pub fn probe() -> HardwareProfile {
    let (gpu, vram_mb, backend) = if let Some((name, mb)) = nvidia() {
        (Some(name), mb, GpuBackend::Nvidia)
    } else if let Some((name, mb)) = amd() {
        (Some(name), mb, GpuBackend::Amd)
    } else if let Some((name, mb)) = apple() {
        (Some(name), mb, GpuBackend::Apple)
    } else {
        (None, 0, GpuBackend::Cpu)
    };
    let (tier, model) = select_tier(vram_mb);
    HardwareProfile {
        gpu,
        vram_mb,
        ram_mb: system_ram_mb(),
        backend,
        tier: tier.to_string(),
        model: model.to_string(),
        ollama: "unknown".to_string(),
        note: String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_all_four_tiers() {
        // < 4 GB → 2b
        assert_eq!(select_tier(0), (TIER_CPU, "qwen3-vl:2b"));
        assert_eq!(select_tier(2048), (TIER_CPU, "qwen3-vl:2b"));
        assert_eq!(select_tier(4095), (TIER_CPU, "qwen3-vl:2b"));
        // 4–7 GB → 4b
        assert_eq!(select_tier(4096), (TIER_4B, "qwen3-vl:4b"));
        assert_eq!(select_tier(6144), (TIER_4B, "qwen3-vl:4b"));
        assert_eq!(select_tier(8191), (TIER_4B, "qwen3-vl:4b"));
        // 8–15 GB → 8b
        assert_eq!(select_tier(8192), (TIER_8B, "qwen3-vl:8b"));
        assert_eq!(select_tier(12288), (TIER_8B, "qwen3-vl:8b"));
        assert_eq!(select_tier(16383), (TIER_8B, "qwen3-vl:8b"));
        // 16 GB+ → 32b
        assert_eq!(select_tier(16384), (TIER_32B, "qwen3-vl:32b"));
        assert_eq!(select_tier(24576), (TIER_32B, "qwen3-vl:32b"));
        assert_eq!(select_tier(48 * 1024), (TIER_32B, "qwen3-vl:32b"));
    }

    #[test]
    fn probe_never_panics_and_returns_a_tier() {
        let p = probe();
        assert!(["cpu", "4b", "8b", "32b"].contains(&p.tier.as_str()));
        assert!(p.model.starts_with("qwen3-vl:"));
        // tier must be consistent with the detected VRAM band
        assert_eq!(select_tier(p.vram_mb).0, p.tier);
    }
}
