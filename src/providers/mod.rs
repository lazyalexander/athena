pub mod anthropic;
pub mod demo;
pub mod http;
pub mod ollama;
pub mod openai_compat;

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::fs_atomic::atomic_write_file;
use crate::model::{CancelCheck, Model, StreamSink};
use crate::types::{Message, ModelOutput, ToolSpec};

pub use anthropic::AnthropicModel;
pub use demo::DemoModel;
pub use http::RetryPolicy;
pub use ollama::OllamaModel;
pub use openai_compat::OpenAICompatModel;

const MAX_PROVIDERS_FILE_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderDescriptor {
    pub id: String,
    pub name: String,
    pub protocol: String,
    pub default_model: String,
    pub configured: bool,
    pub models: Vec<String>,
    pub base_url: String,
    pub key_hint: Option<String>,
    pub is_custom: bool,
    pub context_window: Option<usize>,
    pub source: String,
}

/// Persisted custom API endpoint or built-in provider override stored in `~/.athena/providers.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomProviderEntry {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub protocol: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default)]
    pub default_model: String,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<usize>,
}

/// Input payload accepted when adding or updating a provider via Web UI or API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderUpsertInput {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub protocol: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub clear_key: bool,
    #[serde(default)]
    pub default_model: String,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub context_window: Option<usize>,
    #[serde(default)]
    pub set_default: bool,
}

/// Input payload for live endpoint connection testing (`POST /providers/test`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderTestInput {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub protocol: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub api_key: Option<String>,
}

/// Collection of persisted custom providers and default selection saved in `~/.athena/providers.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomProvidersConfig {
    #[serde(default)]
    pub default_provider: Option<String>,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub providers: BTreeMap<String, CustomProviderEntry>,
}

impl CustomProvidersConfig {
    pub fn global_dir() -> Option<PathBuf> {
        env::var_os("ATHENA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".athena")))
    }

    pub fn load_default() -> Self {
        let Some(dir) = Self::global_dir() else {
            return Self::default();
        };
        Self::load_from_dir(&dir)
    }

    pub fn load_from_dir(dir: &Path) -> Self {
        let Ok(canon_dir) = fs::canonicalize(dir) else {
            return Self::default();
        };
        let target = dir.join("providers.json");
        let Ok(meta) = fs::symlink_metadata(&target) else {
            return Self::default();
        };
        if meta.is_dir() || meta.len() as usize > MAX_PROVIDERS_FILE_BYTES {
            return Self::default();
        }
        let Ok(canon_file) = fs::canonicalize(&target) else {
            return Self::default();
        };
        if !canon_file.starts_with(&canon_dir) || !canon_file.is_file() {
            return Self::default();
        }
        let Ok(raw) = fs::read_to_string(&canon_file) else {
            return Self::default();
        };
        serde_json::from_str::<Self>(&raw).unwrap_or_default()
    }

    pub fn save_default(&self) -> Result<(), String> {
        let dir = Self::global_dir()
            .ok_or_else(|| "cannot resolve HOME or ATHENA_HOME for providers.json".to_string())?;
        self.save_to_dir(&dir)
    }

    pub fn save_to_dir(&self, dir: &Path) -> Result<(), String> {
        fs::create_dir_all(dir)
            .map_err(|e| format!("failed to create config dir {}: {e}", dir.display()))?;
        let target = dir.join("providers.json");
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("failed to serialize providers.json: {e}"))?;
        atomic_write_file(&target, json.as_bytes())
            .map_err(|e| format!("failed to save {}: {e}", target.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&target, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    pub fn upsert(&mut self, input: ProviderUpsertInput) -> Result<CustomProviderEntry, String> {
        let id = normalize_provider_id(&input.id)?;
        let protocol = normalize_protocol(&input.protocol)?;
        let is_builtin = is_builtin_id(&id);
        let base_url = normalize_base_url(&input.base_url, is_builtin)?;

        let prev = self.providers.get(&id).cloned();
        let next_key = if input.clear_key {
            None
        } else {
            match input
                .api_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(k) => Some(k.to_string()),
                None => prev.as_ref().and_then(|p| p.api_key.clone()),
            }
        };

        let name = {
            let trimmed = input.name.trim();
            if !trimmed.is_empty() {
                trimmed.to_string()
            } else if let Some(p) = prev.as_ref().filter(|p| !p.name.trim().is_empty()) {
                p.name.clone()
            } else {
                id.clone()
            }
        };

        let default_model = input.default_model.trim().to_string();
        let mut models = Vec::new();
        if !default_model.is_empty() {
            models.push(default_model.clone());
        }
        for m in input.models {
            let m = m.trim().to_string();
            if !m.is_empty() && !models.contains(&m) {
                models.push(m);
            }
        }

        let context_window = input
            .context_window
            .or_else(|| prev.as_ref().and_then(|p| p.context_window))
            .filter(|w| *w >= 1024);

        let entry = CustomProviderEntry {
            id: id.clone(),
            name,
            protocol: protocol.to_string(),
            base_url,
            api_key: next_key,
            default_model: default_model.clone(),
            models,
            context_window,
        };
        self.providers.insert(id.clone(), entry.clone());

        if input.set_default {
            self.default_provider = Some(id);
            self.default_model = if default_model.is_empty() {
                None
            } else {
                Some(default_model)
            };
        }
        Ok(entry)
    }

    pub fn remove(&mut self, raw_id: &str) -> bool {
        let id = raw_id.trim().to_ascii_lowercase();
        let removed = self.providers.remove(&id).is_some();
        if self.default_provider.as_deref() == Some(id.as_str()) {
            self.default_provider = None;
            self.default_model = None;
        }
        removed
    }
}

fn is_builtin_id(id: &str) -> bool {
    matches!(id, "ollama" | "anthropic" | "openai" | "deepseek" | "demo")
}

fn normalize_provider_id(raw: &str) -> Result<String, String> {
    let id = raw.trim().to_ascii_lowercase();
    if id.is_empty() || id.len() > 48 {
        return Err("provider id must be 1..=48 characters".to_string());
    }
    if id == "demo" || id == "claude" {
        return Err(format!("provider id '{id}' is reserved"));
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        return Err("provider id may contain only lowercase letters, digits, '-' or '_'".to_string());
    }
    Ok(id)
}

fn normalize_protocol(raw: &str) -> Result<&'static str, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "chat_completions" | "openai" | "openai_compat" | "openai-compat" => {
            Ok("chat_completions")
        }
        "anthropic_messages" | "anthropic" | "claude" => Ok("anthropic_messages"),
        "ollama" => Ok("ollama"),
        other => Err(format!(
            "unsupported protocol '{other}' (expected chat_completions, anthropic_messages, or ollama)"
        )),
    }
}

fn normalize_base_url(raw: &str, allow_empty: bool) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/').to_string();
    if trimmed.is_empty() {
        if allow_empty {
            return Ok(String::new());
        }
        return Err("base_url is required for custom API providers".to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return Err("base_url must start with http:// or https://".to_string());
    }
    Ok(trimmed)
}

pub fn mask_api_key(key: &str) -> String {
    let chars: Vec<char> = key.trim().chars().collect();
    if chars.is_empty() {
        return String::new();
    }
    if chars.len() <= 8 {
        return "***".to_string();
    }
    let head: String = chars.iter().take(6).collect();
    let tail: String = chars.iter().skip(chars.len() - 4).collect();
    format!("{head}...{tail}")
}

/// Resolves `--provider` / `--model` (including `<provider>:<model>` shorthand) against built-in and custom providers.
pub fn resolve_provider_model_spec(
    provider_arg: Option<&str>,
    model_arg: Option<&str>,
    custom: &CustomProvidersConfig,
) -> (Option<String>, Option<String>) {
    if let Some(p) = provider_arg.map(str::trim).filter(|s| !s.is_empty()) {
        return (
            Some(p.to_string()),
            model_arg
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
        );
    }
    if let Some(m_raw) = model_arg.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some((left, right)) = m_raw.split_once(':') {
            let pid = left.to_ascii_lowercase();
            let known = matches!(
                pid.as_str(),
                "demo" | "ollama" | "anthropic" | "openai" | "deepseek"
            ) || custom.providers.contains_key(&pid);
            if known && !right.trim().is_empty() {
                return (Some(pid), Some(right.trim().to_string()));
            }
        }
        return (None, Some(m_raw.to_string()));
    }
    (None, None)
}

/// Environment-driven registry for built-in providers:
/// `ollama` (local), `anthropic` (Claude Messages API), `openai` (OpenAI / compatible),
/// `deepseek`, and `demo`.
#[derive(Debug, Clone)]
pub struct ProviderRegistry {
    pub ollama_host: String,
    pub ollama_default_model: Option<String>,
    pub anthropic_base_url: String,
    pub anthropic_api_key: Option<String>,
    pub anthropic_default_model: String,
    pub openai_base_url: String,
    pub openai_api_key: Option<String>,
    pub openai_default_model: String,
    pub deepseek_base_url: String,
    pub deepseek_api_key: Option<String>,
    pub deepseek_default_model: String,
    pub preferred_provider: Option<String>,
    pub preferred_model: Option<String>,
}

impl Default for ProviderRegistry {
    fn default() -> Self {
        Self {
            ollama_host: "http://127.0.0.1:11434".to_string(),
            ollama_default_model: None,
            anthropic_base_url: "https://api.anthropic.com".to_string(),
            anthropic_api_key: None,
            anthropic_default_model: "claude-sonnet-4-6".to_string(),
            openai_base_url: "https://api.openai.com/v1".to_string(),
            openai_api_key: None,
            openai_default_model: "gpt-4o-mini".to_string(),
            deepseek_base_url: "https://api.deepseek.com/v1".to_string(),
            deepseek_api_key: None,
            deepseek_default_model: "deepseek-chat".to_string(),
            preferred_provider: None,
            preferred_model: None,
        }
    }
}

impl ProviderRegistry {
    pub fn from_env() -> Self {
        let env_non_empty = |k: &str| {
            env::var(k)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };

        Self {
            ollama_host: env_non_empty("OLLAMA_HOST")
                .unwrap_or_else(|| "http://127.0.0.1:11434".to_string()),
            ollama_default_model: env_non_empty("OLLAMA_MODEL"),
            anthropic_base_url: env_non_empty("ANTHROPIC_BASE_URL")
                .unwrap_or_else(|| "https://api.anthropic.com".to_string()),
            anthropic_api_key: env_non_empty("ANTHROPIC_API_KEY"),
            anthropic_default_model: env_non_empty("ANTHROPIC_MODEL")
                .unwrap_or_else(|| "claude-sonnet-4-6".to_string()),
            openai_base_url: env_non_empty("OPENAI_BASE_URL")
                .unwrap_or_else(|| "https://api.openai.com/v1".to_string()),
            openai_api_key: env_non_empty("OPENAI_API_KEY"),
            openai_default_model: env_non_empty("OPENAI_MODEL")
                .unwrap_or_else(|| "gpt-4o-mini".to_string()),
            deepseek_base_url: env_non_empty("DEEPSEEK_BASE_URL")
                .unwrap_or_else(|| "https://api.deepseek.com/v1".to_string()),
            deepseek_api_key: env_non_empty("DEEPSEEK_API_KEY"),
            deepseek_default_model: env_non_empty("DEEPSEEK_MODEL")
                .unwrap_or_else(|| "deepseek-chat".to_string()),
            preferred_provider: env_non_empty("ATHENA_PROVIDER"),
            preferred_model: env_non_empty("ATHENA_MODEL"),
        }
    }

    /// Probes local Ollama (fast 600ms timeout) and returns all built-in provider descriptors.
    pub fn descriptors(&self) -> Vec<ProviderDescriptor> {
        self.descriptors_with_custom(&CustomProvidersConfig::default())
    }

    /// Merges built-in providers with persisted custom/overridden entries from `custom`.
    pub fn descriptors_with_custom(&self, custom: &CustomProvidersConfig) -> Vec<ProviderDescriptor> {
        let saved_ollama = custom.providers.get("ollama");
        let effective_ollama_host = saved_ollama
            .map(|c| c.base_url.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.ollama_host);
        let ollama_models = ollama::list_installed_models(effective_ollama_host).unwrap_or_default();
        let ollama_default = saved_ollama
            .map(|c| c.default_model.trim())
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| self.ollama_default_model.clone())
            .or_else(|| pick_preferred_ollama_model(&ollama_models))
            .unwrap_or_else(|| "qwen3:8b".to_string());

        let saved_anth = custom.providers.get("anthropic");
        let effective_anth_url = saved_anth
            .map(|c| c.base_url.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.anthropic_base_url)
            .to_string();
        let effective_anth_key = saved_anth
            .and_then(|c| c.api_key.as_ref())
            .or(self.anthropic_api_key.as_ref());
        let effective_anth_model = saved_anth
            .map(|c| c.default_model.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.anthropic_default_model)
            .to_string();
        let mut anthropic_models = vec![effective_anth_model.clone()];
        for candidate in ["claude-opus-4-6", "claude-haiku-4-5", "claude-sonnet-4-5"] {
            if !anthropic_models.iter().any(|m| m == candidate) {
                anthropic_models.push(candidate.to_string());
            }
        }

        let saved_openai = custom.providers.get("openai");
        let effective_openai_url = saved_openai
            .map(|c| c.base_url.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.openai_base_url)
            .to_string();
        let effective_openai_key = saved_openai
            .and_then(|c| c.api_key.as_ref())
            .or(self.openai_api_key.as_ref());
        let effective_openai_model = saved_openai
            .map(|c| c.default_model.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.openai_default_model)
            .to_string();
        let mut openai_models = vec![effective_openai_model.clone()];
        for candidate in ["gpt-4o", "gpt-4.1-mini"] {
            if !openai_models.iter().any(|m| m == candidate) {
                openai_models.push(candidate.to_string());
            }
        }

        let saved_ds = custom.providers.get("deepseek");
        let effective_ds_url = saved_ds
            .map(|c| c.base_url.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.deepseek_base_url)
            .to_string();
        let effective_ds_key = saved_ds
            .and_then(|c| c.api_key.as_ref())
            .or(self.deepseek_api_key.as_ref());
        let effective_ds_model = saved_ds
            .map(|c| c.default_model.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.deepseek_default_model)
            .to_string();
        let mut ds_models = vec![effective_ds_model.clone()];
        for candidate in ["deepseek-chat", "deepseek-reasoner"] {
            if !ds_models.iter().any(|m| m == candidate) {
                ds_models.push(candidate.to_string());
            }
        }

        let mut list = vec![
            ProviderDescriptor {
                id: "ollama".to_string(),
                name: "Ollama (Local)".to_string(),
                protocol: "ollama".to_string(),
                default_model: ollama_default,
                configured: !ollama_models.is_empty()
                    || self.ollama_default_model.is_some()
                    || saved_ollama.is_some(),
                models: ollama_models,
                base_url: effective_ollama_host.to_string(),
                key_hint: None,
                is_custom: false,
                context_window: saved_ollama.and_then(|c| c.context_window),
                source: if saved_ollama.is_some() {
                    "saved"
                } else {
                    "builtin"
                }
                .to_string(),
            },
            ProviderDescriptor {
                id: "anthropic".to_string(),
                name: "Anthropic Claude".to_string(),
                protocol: "anthropic_messages".to_string(),
                default_model: effective_anth_model,
                configured: effective_anth_key.is_some(),
                models: anthropic_models,
                base_url: effective_anth_url,
                key_hint: effective_anth_key.map(|k| mask_api_key(k)),
                is_custom: false,
                context_window: saved_anth.and_then(|c| c.context_window),
                source: if saved_anth.is_some() {
                    "saved"
                } else if self.anthropic_api_key.is_some() {
                    "env"
                } else {
                    "builtin"
                }
                .to_string(),
            },
            ProviderDescriptor {
                id: "openai".to_string(),
                name: "OpenAI / Compatible".to_string(),
                protocol: "chat_completions".to_string(),
                default_model: effective_openai_model,
                configured: effective_openai_key.is_some(),
                models: openai_models,
                base_url: effective_openai_url,
                key_hint: effective_openai_key.map(|k| mask_api_key(k)),
                is_custom: false,
                context_window: saved_openai.and_then(|c| c.context_window),
                source: if saved_openai.is_some() {
                    "saved"
                } else if self.openai_api_key.is_some() {
                    "env"
                } else {
                    "builtin"
                }
                .to_string(),
            },
            ProviderDescriptor {
                id: "deepseek".to_string(),
                name: "DeepSeek".to_string(),
                protocol: "chat_completions".to_string(),
                default_model: effective_ds_model,
                configured: effective_ds_key.is_some(),
                models: ds_models,
                base_url: effective_ds_url,
                key_hint: effective_ds_key.map(|k| mask_api_key(k)),
                is_custom: false,
                context_window: saved_ds.and_then(|c| c.context_window),
                source: if saved_ds.is_some() {
                    "saved"
                } else if self.deepseek_api_key.is_some() {
                    "env"
                } else {
                    "builtin"
                }
                .to_string(),
            },
            ProviderDescriptor {
                id: "demo".to_string(),
                name: "Demo (Offline)".to_string(),
                protocol: "local_demo".to_string(),
                default_model: "demo".to_string(),
                configured: true,
                models: vec!["demo".to_string()],
                base_url: String::new(),
                key_hint: None,
                is_custom: false,
                context_window: Some(16_384),
                source: "builtin".to_string(),
            },
        ];

        for entry in custom.providers.values() {
            if is_builtin_id(&entry.id) {
                continue;
            }
            let configured = match entry.protocol.as_str() {
                "ollama" => !entry.base_url.trim().is_empty(),
                "anthropic_messages" => entry.api_key.as_deref().is_some_and(|s| !s.is_empty()),
                _ => {
                    !entry.base_url.trim().is_empty()
                        && (entry.api_key.as_deref().is_some_and(|s| !s.is_empty())
                            || is_local_url(&entry.base_url))
                }
            };
            list.push(ProviderDescriptor {
                id: entry.id.clone(),
                name: if entry.name.trim().is_empty() {
                    entry.id.clone()
                } else {
                    entry.name.clone()
                },
                protocol: entry.protocol.clone(),
                default_model: entry.default_model.clone(),
                configured,
                models: if entry.models.is_empty() && !entry.default_model.is_empty() {
                    vec![entry.default_model.clone()]
                } else {
                    entry.models.clone()
                },
                base_url: entry.base_url.clone(),
                key_hint: entry.api_key.as_deref().map(mask_api_key),
                is_custom: true,
                context_window: entry.context_window,
                source: "custom".to_string(),
            });
        }

        list
    }

    /// Chooses the default `(provider, model)` on startup.
    pub fn default_selection(&self) -> (String, Option<String>) {
        self.default_selection_with_custom(&CustomProvidersConfig::default())
    }

    pub fn default_selection_with_custom(
        &self,
        custom: &CustomProvidersConfig,
    ) -> (String, Option<String>) {
        if let Some(p) = custom
            .default_provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return (p.to_ascii_lowercase(), custom.default_model.clone());
        }

        if let Some(p) = &self.preferred_provider {
            return (p.to_ascii_lowercase(), self.preferred_model.clone());
        }

        let ollama_host = custom
            .providers
            .get("ollama")
            .map(|c| c.base_url.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.ollama_host);
        let ollama_models = ollama::list_installed_models(ollama_host).unwrap_or_default();
        if let Some(m) = self
            .ollama_default_model
            .clone()
            .or_else(|| pick_preferred_ollama_model(&ollama_models))
        {
            return ("ollama".to_string(), Some(m));
        }

        if self.anthropic_api_key.is_some()
            || custom
                .providers
                .get("anthropic")
                .and_then(|c| c.api_key.as_ref())
                .is_some()
        {
            let m = custom
                .providers
                .get("anthropic")
                .map(|c| c.default_model.trim())
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| self.anthropic_default_model.clone());
            return ("anthropic".to_string(), Some(m));
        }

        if self.deepseek_api_key.is_some()
            || custom
                .providers
                .get("deepseek")
                .and_then(|c| c.api_key.as_ref())
                .is_some()
        {
            let m = custom
                .providers
                .get("deepseek")
                .map(|c| c.default_model.trim())
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| self.deepseek_default_model.clone());
            return ("deepseek".to_string(), Some(m));
        }

        if self.openai_api_key.is_some()
            || custom
                .providers
                .get("openai")
                .and_then(|c| c.api_key.as_ref())
                .is_some()
        {
            let m = custom
                .providers
                .get("openai")
                .map(|c| c.default_model.trim())
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| self.openai_default_model.clone());
            return ("openai".to_string(), Some(m));
        }

        if let Some((cid, entry)) = custom.providers.iter().find(|(id, e)| {
            !is_builtin_id(id)
                && (e.api_key.as_deref().is_some_and(|k| !k.is_empty()) || is_local_url(&e.base_url))
        }) {
            let m = (!entry.default_model.trim().is_empty()).then(|| entry.default_model.clone());
            return (cid.clone(), m);
        }

        ("demo".to_string(), Some("demo".to_string()))
    }

    /// Optional dedicated compaction model from `ATHENA_COMPACT_PROVIDER` / `ATHENA_COMPACT_MODEL`.
    pub fn build_compactor_model(&self) -> Option<(String, String, Box<dyn Model + Send>)> {
        let provider = env::var("ATHENA_COMPACT_PROVIDER")
            .ok()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())?;
        let model = env::var("ATHENA_COMPACT_MODEL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self.build_model(&provider, model.as_deref()).ok()
    }

    pub fn build_model(
        &self,
        provider_id: &str,
        model_override: Option<&str>,
    ) -> Result<(String, String, Box<dyn Model + Send>), String> {
        self.build_model_with_custom(
            provider_id,
            model_override,
            &CustomProvidersConfig::default(),
        )
    }

    pub fn build_model_with_custom(
        &self,
        provider_id: &str,
        model_override: Option<&str>,
        custom: &CustomProvidersConfig,
    ) -> Result<(String, String, Box<dyn Model + Send>), String> {
        let pid = provider_id.trim().to_ascii_lowercase();
        let chosen_model = model_override
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(ToString::to_string);

        match pid.as_str() {
            "ollama" => {
                let saved = custom.providers.get("ollama");
                let host = saved
                    .map(|c| c.base_url.trim())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&self.ollama_host);
                let installed = ollama::list_installed_models(host).unwrap_or_default();
                let model = chosen_model
                    .or_else(|| {
                        saved
                            .map(|c| c.default_model.trim())
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                    })
                    .or_else(|| self.ollama_default_model.clone())
                    .or_else(|| pick_preferred_ollama_model(&installed))
                    .unwrap_or_else(|| "qwen3:8b".to_string());
                Ok((
                    "ollama".to_string(),
                    model.clone(),
                    Box::new(OllamaModel::new(host, model)),
                ))
            }
            "anthropic" | "claude" => {
                let saved = custom.providers.get("anthropic");
                let key = saved
                    .and_then(|c| c.api_key.clone())
                    .or_else(|| self.anthropic_api_key.clone())
                    .ok_or_else(|| "ANTHROPIC_API_KEY is not set".to_string())?;
                let base_url = saved
                    .map(|c| c.base_url.trim())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&self.anthropic_base_url);
                let model = chosen_model
                    .or_else(|| {
                        saved
                            .map(|c| c.default_model.trim())
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                    })
                    .unwrap_or_else(|| self.anthropic_default_model.clone());
                let client = AnthropicModel::new(base_url, key, &model)?
                    .with_context_window(saved.and_then(|c| c.context_window));
                Ok(("anthropic".to_string(), model, Box::new(client)))
            }
            "openai" => {
                let saved = custom.providers.get("openai");
                let key = saved
                    .and_then(|c| c.api_key.clone())
                    .or_else(|| self.openai_api_key.clone())
                    .ok_or_else(|| "OPENAI_API_KEY is not set".to_string())?;
                let base_url = saved
                    .map(|c| c.base_url.trim())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&self.openai_base_url);
                let model = chosen_model
                    .or_else(|| {
                        saved
                            .map(|c| c.default_model.trim())
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                    })
                    .unwrap_or_else(|| self.openai_default_model.clone());
                let client = OpenAICompatModel::new("openai", base_url, key, &model)?
                    .with_context_window(saved.and_then(|c| c.context_window));
                Ok(("openai".to_string(), model, Box::new(client)))
            }
            "deepseek" => {
                let saved = custom.providers.get("deepseek");
                let key = saved
                    .and_then(|c| c.api_key.clone())
                    .or_else(|| self.deepseek_api_key.clone())
                    .ok_or_else(|| "DEEPSEEK_API_KEY is not set".to_string())?;
                let base_url = saved
                    .map(|c| c.base_url.trim())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&self.deepseek_base_url);
                let model = chosen_model
                    .or_else(|| {
                        saved
                            .map(|c| c.default_model.trim())
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string)
                    })
                    .unwrap_or_else(|| self.deepseek_default_model.clone());
                let client = OpenAICompatModel::new("deepseek", base_url, key, &model)?
                    .with_context_window(saved.and_then(|c| c.context_window));
                Ok(("deepseek".to_string(), model, Box::new(client)))
            }
            "demo" => Ok((
                "demo".to_string(),
                "demo".to_string(),
                Box::new(DemoModel::new()),
            )),
            other => {
                let Some(entry) = custom.providers.get(other) else {
                    let available: Vec<String> = self
                        .descriptors_with_custom(custom)
                        .into_iter()
                        .map(|d| d.id)
                        .collect();
                    return Err(format!(
                        "unknown provider '{other}'. Available: {}",
                        available.join(", ")
                    ));
                };
                let model = chosen_model
                    .or_else(|| {
                        let m = entry.default_model.trim();
                        if m.is_empty() { None } else { Some(m.to_string()) }
                    })
                    .ok_or_else(|| format!("provider '{other}' requires a model name"))?;
                match entry.protocol.as_str() {
                    "ollama" => Ok((
                        entry.id.clone(),
                        model.clone(),
                        Box::new(OllamaModel::new(&entry.base_url, model)),
                    )),
                    "anthropic_messages" => {
                        let key = entry.api_key.clone().ok_or_else(|| {
                            format!("provider '{other}' requires an API key")
                        })?;
                        let client = AnthropicModel::new(&entry.base_url, key, &model)?
                            .with_context_window(entry.context_window);
                        Ok((entry.id.clone(), model, Box::new(client)))
                    }
                    _ => {
                        let key = entry.api_key.clone().unwrap_or_default();
                        if key.is_empty() && !is_local_url(&entry.base_url) {
                            return Err(format!("provider '{other}' requires an API key"));
                        }
                        let client = OpenAICompatModel::new_with_optional_key(
                            &entry.id,
                            &entry.base_url,
                            key,
                            &model,
                        )?
                        .with_context_window(entry.context_window);
                        Ok((entry.id.clone(), model, Box::new(client)))
                    }
                }
            }
        }
    }

    /// Probes a provider endpoint using `GET /models` (or `/v1/models`, `/api/tags`) without spending tokens.
    pub fn test_connection_with_custom(
        &self,
        input: &ProviderTestInput,
        custom: &CustomProvidersConfig,
    ) -> Result<String, String> {
        let pid = input.id.trim().to_ascii_lowercase();
        if pid == "demo" {
            return Ok("Demo offline provider is always ready.".to_string());
        }

        let saved = custom.providers.get(&pid);
        let protocol = if !input.protocol.trim().is_empty() {
            normalize_protocol(&input.protocol)?.to_string()
        } else if let Some(s) = saved {
            s.protocol.clone()
        } else {
            match pid.as_str() {
                "anthropic" | "claude" => "anthropic_messages".to_string(),
                "ollama" => "ollama".to_string(),
                _ => "chat_completions".to_string(),
            }
        };

        let raw_base = input.base_url.trim();
        let base_url = if !raw_base.is_empty() {
            normalize_base_url(raw_base, false)?
        } else if let Some(s) = saved.filter(|s| !s.base_url.trim().is_empty()) {
            s.base_url.clone()
        } else {
            match pid.as_str() {
                "anthropic" | "claude" => self.anthropic_base_url.clone(),
                "openai" => self.openai_base_url.clone(),
                "deepseek" => self.deepseek_base_url.clone(),
                "ollama" => self.ollama_host.clone(),
                _ => return Err("base_url is required to test connection".to_string()),
            }
        };

        let api_key = input
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| saved.and_then(|s| s.api_key.clone()))
            .or_else(|| match pid.as_str() {
                "anthropic" | "claude" => self.anthropic_api_key.clone(),
                "openai" => self.openai_api_key.clone(),
                "deepseek" => self.deepseek_api_key.clone(),
                _ => None,
            })
            .unwrap_or_default();

        if protocol == "anthropic_messages" && api_key.is_empty() {
            return Err("API key is required to test Anthropic endpoint".to_string());
        }
        if protocol == "chat_completions" && api_key.is_empty() && !is_local_url(&base_url) {
            return Err("API key is required to test remote endpoint".to_string());
        }

        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(8)))
            .http_status_as_error(false)
            .build()
            .into();

        let probe_url = match protocol.as_str() {
            "ollama" => format!("{}/api/tags", base_url.trim_end_matches('/')),
            "anthropic_messages" => {
                let root = base_url.trim_end_matches('/');
                let root = root.strip_suffix("/v1").unwrap_or(root);
                format!("{root}/v1/models")
            }
            _ => format!("{}/models", base_url.trim_end_matches('/')),
        };

        let mut req = agent.get(&probe_url);
        if protocol == "anthropic_messages" {
            req = req
                .header("x-api-key", &api_key)
                .header("anthropic-version", "2023-06-01");
        } else if !api_key.is_empty() {
            req = req.header("Authorization", &format!("Bearer {api_key}"));
        }

        let resp = req
            .call()
            .map_err(|e| format!("connection error reaching {probe_url}: {e}"))?;
        let status = resp.status().as_u16();
        match status {
            200..=299 => Ok(format!("Connected (HTTP {status} from {probe_url})")),
            401 | 403 => Err(format!("Authentication failed (HTTP {status} from {probe_url})")),
            404 | 405 => Ok(format!(
                "Endpoint reachable (HTTP {status} on {probe_url}; model list route not exposed, auth accepted)"
            )),
            _ => Err(format!("Endpoint returned HTTP {status} from {probe_url}")),
        }
    }
}

fn is_local_url(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.starts_with("http://127.0.0.1")
        || lower.starts_with("http://localhost")
        || lower.starts_with("http://[::1]")
        || lower.starts_with("https://127.0.0.1")
        || lower.starts_with("https://localhost")
}

fn pick_preferred_ollama_model(installed: &[String]) -> Option<String> {
    for preferred in [
        "qwen3:8b",
        "qwen3-coder:latest",
        "qwen3:1.7b",
        "qwen3-coder:30b",
    ] {
        if installed.iter().any(|m| m == preferred) {
            return Some(preferred.to_string());
        }
    }
    installed.first().cloned()
}

/// Runtime-switchable `Model` adapter used by CLI and Web sessions.
pub struct SwitchableModel {
    registry: Arc<ProviderRegistry>,
    live_providers: bool,
    providers_dir_override: Option<PathBuf>,
    provider_id: String,
    model_name: String,
    cache_key: Option<String>,
    inner: Box<dyn Model + Send>,
}

impl SwitchableModel {
    pub fn from_registry(registry: Arc<ProviderRegistry>) -> Self {
        Self::new_internal(registry, false, None)
    }

    /// Creates a `SwitchableModel` that resolves custom/overridden providers dynamically from
    /// `$ATHENA_HOME/providers.json` or `~/.athena/providers.json`.
    pub fn from_live_registry(registry: Arc<ProviderRegistry>) -> Self {
        Self::new_internal(registry, true, None)
    }

    pub fn from_registry_with_dir(registry: Arc<ProviderRegistry>, providers_dir: PathBuf) -> Self {
        Self::new_internal(registry, true, Some(providers_dir))
    }

    fn new_internal(
        registry: Arc<ProviderRegistry>,
        live_providers: bool,
        providers_dir_override: Option<PathBuf>,
    ) -> Self {
        let custom = if live_providers {
            match &providers_dir_override {
                Some(dir) => CustomProvidersConfig::load_from_dir(dir),
                None => CustomProvidersConfig::load_default(),
            }
        } else {
            CustomProvidersConfig::default()
        };
        let (default_provider, default_model) = registry.default_selection_with_custom(&custom);
        let (provider_id, model_name, inner) = registry
            .build_model_with_custom(&default_provider, default_model.as_deref(), &custom)
            .unwrap_or_else(|_| {
                (
                    "demo".to_string(),
                    "demo".to_string(),
                    Box::new(DemoModel::new()),
                )
            });
        Self {
            registry,
            live_providers,
            providers_dir_override,
            provider_id,
            model_name,
            cache_key: None,
            inner,
        }
    }

    fn load_custom(&self) -> CustomProvidersConfig {
        if !self.live_providers {
            return CustomProvidersConfig::default();
        }
        match &self.providers_dir_override {
            Some(dir) => CustomProvidersConfig::load_from_dir(dir),
            None => CustomProvidersConfig::load_default(),
        }
    }
}

impl Model for SwitchableModel {
    fn generate(
        &mut self,
        messages: &[Message],
        tools: &[ToolSpec],
    ) -> Result<ModelOutput, String> {
        self.inner.generate(messages, tools)
    }

    fn generate_with_limit(
        &mut self,
        messages: &[Message],
        tools: &[ToolSpec],
        max_output_tokens: Option<usize>,
    ) -> Result<ModelOutput, String> {
        self.inner
            .generate_with_limit(messages, tools, max_output_tokens)
    }

    fn generate_stream(
        &mut self,
        messages: &[Message],
        tools: &[ToolSpec],
        max_output_tokens: Option<usize>,
        is_cancelled: CancelCheck<'_>,
        on_delta: StreamSink<'_>,
    ) -> Result<ModelOutput, String> {
        self.inner
            .generate_stream(messages, tools, max_output_tokens, is_cancelled, on_delta)
    }

    fn context_window(&self) -> Option<usize> {
        if let Ok(raw) = env::var("ATHENA_CONTEXT_WINDOW")
            && let Ok(parsed) = raw.trim().parse::<usize>()
            && parsed >= 1024
        {
            return Some(parsed);
        }
        self.inner.context_window()
    }

    fn supports_llm_compaction(&self) -> bool {
        self.provider_id != "demo" && self.inner.supports_llm_compaction()
    }

    fn model_label(&self) -> Option<(String, String)> {
        Some((self.provider_id.clone(), self.model_name.clone()))
    }

    fn switch_model(
        &mut self,
        provider: &str,
        model: Option<&str>,
    ) -> Result<(String, String), String> {
        let custom = self.load_custom();
        let (next_pid, next_model, mut next_inner) =
            self.registry.build_model_with_custom(provider, model, &custom)?;
        if let Some(key) = &self.cache_key {
            next_inner.set_cache_key(key);
        }
        self.provider_id = next_pid.clone();
        self.model_name = next_model.clone();
        self.inner = next_inner;
        Ok((next_pid, next_model))
    }

    fn set_cache_key(&mut self, key: &str) {
        let trimmed = key.trim();
        self.cache_key = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
        self.inner.set_cache_key(trimmed);
    }
}
