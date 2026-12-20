//! `kennari-vision` — the local "Eyes" sidecar: a non-blocking hardware probe plus an Ollama VLM
//! client used to inspect screenshots without spending cloud image tokens.
//!
//! Nothing here is required for text-only coding: if Ollama or the tier model is missing, callers
//! get a `status`/`setup_hint` describing what to install rather than an error.

pub mod client;
pub mod probe;

pub use client::{
    format_observation, image_to_base64, observe, setup_hint, status, InteractiveElement,
    OllamaStatus, VisionObservation, DEFAULT_OLLAMA_URL,
};
pub use probe::{probe, select_tier, system_ram_mb};
