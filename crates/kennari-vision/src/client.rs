//! Ollama VLM client ("Eyes"): reachability/model checks and a screenshot → JSON observation call.
//!
//! Every network call is bounded by a short timeout and returns `Result`/status values, never
//! panicking — a missing or un-pulled model disables eyes with a setup hint while text-only coding
//! continues normally.

use anyhow::{Context, Result};
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

/// Default local Ollama endpoint.
pub const DEFAULT_OLLAMA_URL: &str = "http://127.0.0.1:11434";
const STATUS_TIMEOUT: Duration = Duration::from_millis(1500);
const GENERATE_TIMEOUT: Duration = Duration::from_secs(120);

/// Result of checking the local Ollama daemon and the chosen model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OllamaStatus {
    pub reachable: bool,
    pub has_model: bool,
    pub models: Vec<String>,
    pub base_url: String,
    pub model: String,
}

impl OllamaStatus {
    /// Ready to inspect screenshots.
    pub fn ready(&self) -> bool {
        self.reachable && self.has_model
    }
}

/// One clickable/interactive element the VLM located, in screenshot pixel coordinates.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InteractiveElement {
    pub label: String,
    pub x: i64,
    pub y: i64,
}

/// The compact JSON observation returned by the eyes.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct VisionObservation {
    #[serde(default)]
    pub visible_text: String,
    #[serde(default)]
    pub layout_issues: Vec<String>,
    #[serde(default)]
    pub interactive_elements: Vec<InteractiveElement>,
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_millis(800))
        .build()
        .unwrap_or_default()
}

/// Whether `model` (e.g. `qwen3-vl:4b`) is present in the daemon's model list. A tag-specific
/// query requires an exact/prefixed tag match; a bare name matches any tag of that model.
fn model_present(models: &[String], model: &str) -> bool {
    if model.contains(':') {
        models
            .iter()
            .any(|m| m == model || m.starts_with(&format!("{}:", model)))
    } else {
        models
            .iter()
            .any(|m| m == model || m.split(':').next() == Some(model))
    }
}

/// Check that Ollama answers and the requested model is pulled. Never errors — reports status.
pub async fn status(base_url: &str, model: &str) -> OllamaStatus {
    let url = format!("{}/api/tags", base_url.trim_end_matches('/'));
    let mut st = OllamaStatus {
        reachable: false,
        has_model: false,
        models: Vec::new(),
        base_url: base_url.to_string(),
        model: model.to_string(),
    };
    match client().get(&url).timeout(STATUS_TIMEOUT).send().await {
        Ok(resp) if resp.status().is_success() => {
            st.reachable = true;
            if let Ok(v) = resp.json::<serde_json::Value>().await {
                if let Some(arr) = v.get("models").and_then(|m| m.as_array()) {
                    st.models = arr
                        .iter()
                        .filter_map(|m| m.get("name").and_then(|n| n.as_str()).map(String::from))
                        .collect();
                }
            }
            st.has_model = model_present(&st.models, model);
        }
        _ => {}
    }
    st
}

/// A clear, actionable setup hint — empty when vision is ready.
pub fn setup_hint(st: &OllamaStatus, model: &str) -> String {
    if !st.reachable {
        format!(
            "Vision sidecar offline: Ollama not reachable at {}. Install it from \
             https://ollama.com/download and run `ollama serve`. Text-only coding continues normally.",
            st.base_url
        )
    } else if !st.has_model {
        format!(
            "Vision model `{}` is not pulled. Run `ollama pull {}` to enable screenshot \
             inspection. Text-only coding continues normally.",
            model, model
        )
    } else {
        String::new()
    }
}

/// Send a base64 PNG + structured prompt to the local VLM and parse the JSON observation.
pub async fn observe(
    base_url: &str,
    model: &str,
    image_b64: &str,
    prompt: &str,
) -> Result<VisionObservation> {
    let url = format!("{}/api/generate", base_url.trim_end_matches('/'));
    let instruction = format!(
        "You are a UI inspection assistant. Inspect the screenshot and reply with ONLY compact \
         JSON of shape {{\"visible_text\": string, \"layout_issues\": [string], \
         \"interactive_elements\": [{{\"label\": string, \"x\": int, \"y\": int}}]}}. \
         Be terse. Extra focus: {}",
        prompt.trim()
    );
    let body = serde_json::json!({
        "model": model,
        "prompt": instruction,
        "images": [image_b64],
        "stream": false,
        "format": "json",
        "options": { "temperature": 0 }
    });
    let resp = client()
        .post(&url)
        .json(&body)
        .timeout(GENERATE_TIMEOUT)
        .send()
        .await
        .context("failed to reach Ollama /api/generate")?;
    if !resp.status().is_success() {
        anyhow::bail!("Ollama returned HTTP {}", resp.status());
    }
    let v: serde_json::Value = resp.json().await.context("invalid Ollama response")?;
    let raw = v
        .get("response")
        .and_then(|r| r.as_str())
        .unwrap_or_default()
        .to_string();
    match serde_json::from_str::<VisionObservation>(&raw) {
        Ok(obs) => Ok(obs),
        Err(_) => Ok(VisionObservation {
            visible_text: raw,
            layout_issues: Vec::new(),
            interactive_elements: Vec::new(),
        }),
    }
}

/// Base64-encode an image file for the Ollama `images` array.
pub fn image_to_base64(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path).with_context(|| format!("cannot read image {}", path.display()))?;
    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
}

/// Render an observation as compact text for the model to read.
pub fn format_observation(obs: &VisionObservation) -> String {
    let mut out = String::new();
    out.push_str("visible_text: ");
    out.push_str(obs.visible_text.trim());
    out.push('\n');
    if obs.layout_issues.is_empty() {
        out.push_str("layout_issues: none\n");
    } else {
        out.push_str("layout_issues:\n");
        for i in &obs.layout_issues {
            out.push_str(&format!("  - {}\n", i));
        }
    }
    if !obs.interactive_elements.is_empty() {
        out.push_str("interactive_elements:\n");
        for e in &obs.interactive_elements {
            out.push_str(&format!("  - {} @ ({}, {})\n", e.label, e.x, e.y));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_present_matches_tag_and_base() {
        let models = vec!["llama3:8b".to_string(), "qwen3-vl:4b".to_string()];
        assert!(model_present(&models, "qwen3-vl:4b"));
        assert!(model_present(&models, "qwen3-vl"));
        assert!(!model_present(&models, "qwen3-vl:32b"));
        assert!(!model_present(&models, "missing"));
    }

    #[test]
    fn setup_hint_covers_offline_and_missing() {
        let offline = OllamaStatus {
            reachable: false,
            has_model: false,
            models: vec![],
            base_url: DEFAULT_OLLAMA_URL.into(),
            model: "qwen3-vl:4b".into(),
        };
        let h = setup_hint(&offline, "qwen3-vl:4b");
        assert!(h.contains("not reachable") && h.contains("ollama serve"));

        let missing = OllamaStatus {
            reachable: true,
            has_model: false,
            models: vec!["llama3:8b".into()],
            base_url: DEFAULT_OLLAMA_URL.into(),
            model: "qwen3-vl:4b".into(),
        };
        let h = setup_hint(&missing, "qwen3-vl:4b");
        assert!(h.contains("not pulled") && h.contains("ollama pull qwen3-vl:4b"));

        let ready = OllamaStatus {
            reachable: true,
            has_model: true,
            models: vec!["qwen3-vl:4b".into()],
            base_url: DEFAULT_OLLAMA_URL.into(),
            model: "qwen3-vl:4b".into(),
        };
        assert!(setup_hint(&ready, "qwen3-vl:4b").is_empty());
        assert!(ready.ready());
    }

    #[test]
    fn observation_parse_and_format() {
        let json = r#"{"visible_text":"Hello","layout_issues":["nav overlaps hero"],"interactive_elements":[{"label":"Sign in","x":120,"y":40}]}"#;
        let obs: VisionObservation = serde_json::from_str(json).unwrap();
        assert_eq!(obs.visible_text, "Hello");
        assert_eq!(obs.layout_issues.len(), 1);
        assert_eq!(obs.interactive_elements[0].label, "Sign in");
        let text = format_observation(&obs);
        assert!(text.contains("Hello") && text.contains("nav overlaps hero") && text.contains("Sign in @ (120, 40)"));
    }

    #[test]
    fn observation_defaults_when_fields_absent() {
        let obs: VisionObservation = serde_json::from_str("{}").unwrap();
        assert_eq!(obs, VisionObservation::default());
    }

    #[tokio::test]
    async fn status_is_unreachable_against_dead_endpoint() {
        // Port 1 is never a listening Ollama; the check must return cleanly, not hang or panic.
        let st = status("http://127.0.0.1:1", "qwen3-vl:4b").await;
        assert!(!st.reachable);
        assert!(!st.ready());
    }
}
