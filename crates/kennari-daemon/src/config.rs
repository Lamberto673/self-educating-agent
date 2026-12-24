//! Daemon configuration: API key, primary model, and OpenRouter fallback providers.
//!
//! - API key: `OPENROUTER_API_KEY` from the environment, falling back to `~/.hermes/.env`.
//! - Primary model: `HERMES_LLM_MODEL` (default `deepseek/deepseek-v4.1-flash`).
//! - Fallbacks: `fallback_providers` in `~/.hermes/config.yaml`.

use serde::Deserialize;
use std::path::{Path, PathBuf};

pub const DEFAULT_MODEL: &str = "deepseek/deepseek-v4.1-flash";
pub const DEFAULT_BASE_URL: &str = "https://openrouter.ai/api/v1";
pub const DEFAULT_FALLBACK_MODELS: &[&str] = &["z-ai/glm-5.3-flash", "minimax/minimax-m3.1-flash"];
/// Context window shown in the composer footer when the provider does not advertise one.
pub const DEFAULT_CTX_MAX: usize = 128_000;

/// Real context window of the 1M-token model families (DeepSeek V4.x, GLM-5.x, MiniMax M3.x).
pub const LARGE_CTX_MAX: usize = 1_048_576;

/// `KENNARI_CTX_MAX` override, if set to a positive integer (`1_048_576` underscores allowed).
pub fn ctx_override() -> Option<usize> {
    std::env::var("KENNARI_CTX_MAX")
        .ok()
        .and_then(|v| v.trim().replace('_', "").parse::<usize>().ok())
        .filter(|v| *v > 0)
}

/// Context window for `model`: the override when given, else the known family size, else
/// [`DEFAULT_CTX_MAX`].
pub fn model_ctx_max(model: &str, override_: Option<usize>) -> usize {
    if let Some(v) = override_ {
        return v;
    }
    let m = model.to_lowercase();
    if m.contains("deepseek-v4") || m.contains("glm-5") || m.contains("minimax-m3") {
        LARGE_CTX_MAX
    } else {
        DEFAULT_CTX_MAX
    }
}

/// One fallback provider entry from `~/.hermes/config.yaml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FallbackProvider {
    pub provider: String,
    pub model: String,
    pub base_url: String,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    pub fallback_providers: Vec<FallbackProvider>,
    /// Context window for the composer footer.
    pub ctx_max: usize,
}

impl Config {
    /// Load configuration from the environment and the Hermes config file.
    pub fn load() -> Self {
        let api_key = std::env::var("OPENROUTER_API_KEY")
            .ok()
            .filter(|k| !k.trim().is_empty())
            .or_else(|| api_key_from_hermes_env())
            .unwrap_or_default();

        let model = std::env::var("HERMES_LLM_MODEL")
            .ok()
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_MODEL.to_string());

        let base_url = std::env::var("HERMES_LLM_BASE_URL")
            .ok()
            .filter(|u| !u.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());

        let fallback_providers = match hermes_config_path() {
            Some(path) if path.exists() => std::fs::read_to_string(&path)
                .map(|text| parse_fallback_providers(&text))
                .unwrap_or_else(|_| default_fallbacks()),
            _ => default_fallbacks(),
        };

        let ctx_max = model_ctx_max(&model, ctx_override());

        Self {
            api_key,
            base_url,
            model,
            fallback_providers,
            ctx_max,
        }
    }

    /// Context window for whichever model of the chain actually answered.
    pub fn ctx_for(&self, model: &str) -> usize {
        if model == self.model {
            self.ctx_max
        } else {
            model_ctx_max(model, ctx_override())
        }
    }

    /// Smallest context window in the failover chain: a prompt that fits it fits every model that
    /// may end up answering.
    pub fn min_ctx(&self) -> usize {
        self.model_chain().iter().map(|m| self.ctx_for(m)).min().unwrap_or(self.ctx_max)
    }

    /// The ordered model list sent to OpenRouter: primary first, then each fallback.
    pub fn model_chain(&self) -> Vec<String> {
        let mut chain = vec![self.model.clone()];
        for f in &self.fallback_providers {
            if !chain.contains(&f.model) {
                chain.push(f.model.clone());
            }
        }
        chain
    }
}

fn hermes_config_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(Path::new(&home).join(".hermes").join("config.yaml"))
}

fn hermes_env_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(Path::new(&home).join(".hermes").join(".env"))
}

/// Read `OPENROUTER_API_KEY` (or `HERMES_LLM_API_KEY`) from `~/.hermes/.env`.
fn api_key_from_hermes_env() -> Option<String> {
    let path = hermes_env_path()?;
    let text = std::fs::read_to_string(path).ok()?;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        for key in ["OPENROUTER_API_KEY", "HERMES_LLM_API_KEY"] {
            if let Some(rest) = line.strip_prefix(key) {
                if let Some(val) = rest.strip_prefix('=') {
                    let v = val.trim().trim_matches('"').trim_matches('\'').trim();
                    if !v.is_empty() {
                        return Some(v.to_string());
                    }
                }
            }
        }
    }
    None
}

fn default_fallbacks() -> Vec<FallbackProvider> {
    DEFAULT_FALLBACK_MODELS
        .iter()
        .map(|m| FallbackProvider {
            provider: "openrouter".into(),
            model: (*m).to_string(),
            base_url: DEFAULT_BASE_URL.to_string(),
        })
        .collect()
}

#[derive(Deserialize)]
struct ConfigRoot {
    #[serde(default)]
    fallback_providers: Vec<RawProvider>,
}

#[derive(Deserialize)]
struct RawProvider {
    provider: Option<String>,
    model: Option<String>,
    base_url: Option<String>,
}

/// Parse the `fallback_providers` list from a `config.yaml` body. Entries without a model are
/// dropped; an empty or absent list yields the built-in defaults.
pub fn parse_fallback_providers(yaml: &str) -> Vec<FallbackProvider> {
    let root: ConfigRoot = match serde_yaml::from_str(yaml) {
        Ok(r) => r,
        Err(_) => return default_fallbacks(),
    };
    let providers: Vec<FallbackProvider> = root
        .fallback_providers
        .into_iter()
        .filter_map(|p| {
            let model = p.model?.trim().to_string();
            if model.is_empty() {
                return None;
            }
            Some(FallbackProvider {
                provider: p.provider.unwrap_or_else(|| "openrouter".into()),
                model,
                base_url: p.base_url.unwrap_or_else(|| DEFAULT_BASE_URL.into()),
            })
        })
        .collect();
    if providers.is_empty() {
        default_fallbacks()
    } else {
        providers
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sample_fallback_providers() {
        let yaml = r#"
model:
  default: deepseek/deepseek-v4.1-flash
fallback_providers:
  - provider: openrouter
    model: z-ai/glm-5.3-flash
    base_url: https://openrouter.ai/api/v1
  - provider: openrouter
    model: minimax/minimax-m3.1-flash
    base_url: https://openrouter.ai/api/v1
"#;
        let fb = parse_fallback_providers(yaml);
        assert_eq!(fb.len(), 2);
        assert_eq!(fb[0].model, "z-ai/glm-5.3-flash");
        assert_eq!(fb[1].model, "minimax/minimax-m3.1-flash");
        assert_eq!(fb[0].base_url, "https://openrouter.ai/api/v1");
    }

    #[test]
    fn empty_fallback_list_uses_defaults() {
        let fb = parse_fallback_providers("model:\n  default: x\n");
        assert_eq!(fb.len(), DEFAULT_FALLBACK_MODELS.len());
        assert_eq!(fb[0].model, DEFAULT_FALLBACK_MODELS[0]);
    }

    #[test]
    fn malformed_yaml_uses_defaults() {
        let fb = parse_fallback_providers(":::not yaml:::");
        assert_eq!(fb.len(), DEFAULT_FALLBACK_MODELS.len());
    }

    #[test]
    fn model_chain_has_primary_then_fallbacks() {
        let cfg = Config {
            api_key: "k".into(),
            base_url: DEFAULT_BASE_URL.into(),
            model: DEFAULT_MODEL.into(),
            fallback_providers: default_fallbacks(),
            ctx_max: DEFAULT_CTX_MAX,
        };
        let chain = cfg.model_chain();
        assert_eq!(chain[0], DEFAULT_MODEL);
        assert!(chain.contains(&"z-ai/glm-5.3-flash".to_string()));
        assert_eq!(chain.len(), 3);
    }

    #[test]
    fn min_ctx_is_the_smallest_window_in_the_chain() {
        let mut cfg = Config {
            api_key: String::new(),
            base_url: DEFAULT_BASE_URL.into(),
            model: DEFAULT_MODEL.into(),
            fallback_providers: default_fallbacks(),
            ctx_max: LARGE_CTX_MAX,
        };
        assert_eq!(cfg.min_ctx(), LARGE_CTX_MAX);
        cfg.fallback_providers[1].model = "some/unknown".into();
        assert_eq!(cfg.min_ctx(), DEFAULT_CTX_MAX);
    }

    #[test]
    fn ctx_max_uses_real_model_windows_and_override() {
        assert_eq!(model_ctx_max("deepseek/deepseek-v4.1-flash", None), 1_048_576);
        assert_eq!(model_ctx_max("z-ai/glm-5.3-flash", None), 1_048_576);
        assert_eq!(model_ctx_max("minimax/minimax-m3.1-flash", None), 1_048_576);
        assert_eq!(model_ctx_max("some/unknown", None), DEFAULT_CTX_MAX);
        assert_eq!(model_ctx_max("deepseek/deepseek-v4.1-flash", Some(64_000)), 64_000);
    }
}
