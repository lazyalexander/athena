pub mod demo;
pub mod ollama;
pub mod openai_compat;

use std::env;
use std::sync::Arc;

use crate::model::Model;
use crate::types::{Message, ModelOutput, ToolSpec};

pub use demo::DemoModel;
pub use ollama::OllamaModel;
pub use openai_compat::OpenAICompatModel;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderDescriptor {
    pub id: String,
    pub name: String,
    pub protocol: String,
    pub default_model: String,
    pub configured: bool,
    pub models: Vec<String>,
}

/// Environment-driven registry for Step 1 built-in providers:
/// `ollama` (local), `openai` (OpenAI / compatible), `deepseek`, and `demo`.
#[derive(Debug, Clone)]
pub struct ProviderRegistry {
    pub ollama_host: String,
    pub ollama_default_model: Option<String>,
    pub openai_base_url: String,
    pub openai_api_key: Option<String>,
    pub openai_default_model: String,
    pub deepseek_base_url: String,
    pub deepseek_api_key: Option<String>,
    pub deepseek_default_model: String,
    pub preferred_provider: Option<String>,
    pub preferred_model: Option<String>,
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
        let ollama_models = ollama::list_installed_models(&self.ollama_host).unwrap_or_default();
        let ollama_default = self
            .ollama_default_model
            .clone()
            .or_else(|| pick_preferred_ollama_model(&ollama_models))
            .unwrap_or_else(|| "qwen3:8b".to_string());

        vec![
            ProviderDescriptor {
                id: "ollama".to_string(),
                name: "Ollama (Local)".to_string(),
                protocol: "ollama".to_string(),
                default_model: ollama_default,
                configured: !ollama_models.is_empty() || self.ollama_default_model.is_some(),
                models: ollama_models,
            },
            ProviderDescriptor {
                id: "openai".to_string(),
                name: "OpenAI / Compatible".to_string(),
                protocol: "chat_completions".to_string(),
                default_model: self.openai_default_model.clone(),
                configured: self.openai_api_key.is_some(),
                models: vec![
                    self.openai_default_model.clone(),
                    "gpt-4o".to_string(),
                    "gpt-4.1-mini".to_string(),
                ],
            },
            ProviderDescriptor {
                id: "deepseek".to_string(),
                name: "DeepSeek".to_string(),
                protocol: "chat_completions".to_string(),
                default_model: self.deepseek_default_model.clone(),
                configured: self.deepseek_api_key.is_some(),
                models: vec!["deepseek-chat".to_string(), "deepseek-reasoner".to_string()],
            },
            ProviderDescriptor {
                id: "demo".to_string(),
                name: "Demo (Offline)".to_string(),
                protocol: "local_demo".to_string(),
                default_model: "demo".to_string(),
                configured: true,
                models: vec!["demo".to_string()],
            },
        ]
    }

    /// Chooses the default `(provider, model)` on startup.
    pub fn default_selection(&self) -> (String, Option<String>) {
        if let Some(p) = &self.preferred_provider {
            return (p.to_ascii_lowercase(), self.preferred_model.clone());
        }

        let ollama_models = ollama::list_installed_models(&self.ollama_host).unwrap_or_default();
        if let Some(m) = self
            .ollama_default_model
            .clone()
            .or_else(|| pick_preferred_ollama_model(&ollama_models))
        {
            return ("ollama".to_string(), Some(m));
        }

        if self.deepseek_api_key.is_some() {
            return (
                "deepseek".to_string(),
                Some(self.deepseek_default_model.clone()),
            );
        }

        if self.openai_api_key.is_some() {
            return (
                "openai".to_string(),
                Some(self.openai_default_model.clone()),
            );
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
        let pid = provider_id.trim().to_ascii_lowercase();
        let chosen_model = model_override
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(ToString::to_string);

        match pid.as_str() {
            "ollama" => {
                let installed =
                    ollama::list_installed_models(&self.ollama_host).unwrap_or_default();
                let model = chosen_model
                    .or_else(|| self.ollama_default_model.clone())
                    .or_else(|| pick_preferred_ollama_model(&installed))
                    .unwrap_or_else(|| "qwen3:8b".to_string());
                Ok((
                    "ollama".to_string(),
                    model.clone(),
                    Box::new(OllamaModel::new(&self.ollama_host, model)),
                ))
            }
            "openai" => {
                let key = self
                    .openai_api_key
                    .clone()
                    .ok_or_else(|| "OPENAI_API_KEY is not set".to_string())?;
                let model = chosen_model.unwrap_or_else(|| self.openai_default_model.clone());
                let client = OpenAICompatModel::new("openai", &self.openai_base_url, key, &model)?;
                Ok(("openai".to_string(), model, Box::new(client)))
            }
            "deepseek" => {
                let key = self
                    .deepseek_api_key
                    .clone()
                    .ok_or_else(|| "DEEPSEEK_API_KEY is not set".to_string())?;
                let model = chosen_model.unwrap_or_else(|| self.deepseek_default_model.clone());
                let client =
                    OpenAICompatModel::new("deepseek", &self.deepseek_base_url, key, &model)?;
                Ok(("deepseek".to_string(), model, Box::new(client)))
            }
            "demo" => Ok((
                "demo".to_string(),
                "demo".to_string(),
                Box::new(DemoModel::new()),
            )),
            other => Err(format!(
                "unknown provider '{other}'. Available: ollama, openai, deepseek, demo"
            )),
        }
    }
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
    provider_id: String,
    model_name: String,
    cache_key: Option<String>,
    inner: Box<dyn Model + Send>,
}

impl SwitchableModel {
    pub fn from_registry(registry: Arc<ProviderRegistry>) -> Self {
        let (default_provider, default_model) = registry.default_selection();
        let (provider_id, model_name, inner) = registry
            .build_model(&default_provider, default_model.as_deref())
            .unwrap_or_else(|_| {
                (
                    "demo".to_string(),
                    "demo".to_string(),
                    Box::new(DemoModel::new()),
                )
            });
        Self {
            registry,
            provider_id,
            model_name,
            cache_key: None,
            inner,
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
        let (next_pid, next_model, mut next_inner) = self.registry.build_model(provider, model)?;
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
