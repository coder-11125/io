use crate::pricing::ModelPricing;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub provider: ProviderConfig,
    #[serde(default)]
    pub session: SessionConfig,
    #[serde(default)]
    pub permissions: PermissionConfig,
    #[serde(default = "default_theme")]
    pub theme: String,
    /// Lifecycle hooks (shell commands run around tool calls, prompts and
    /// turns). Read from the global config only — see `hooks.rs`.
    #[serde(default)]
    pub hooks: crate::hooks::HooksConfig,
    /// Extended thinking: let the model reason before it answers.
    #[serde(default)]
    pub thinking: ThinkingConfig,
    /// Secret redaction and the audit log.
    #[serde(default)]
    pub security: SecurityConfig,
    /// Desktop / webhook notifications for long turns and approvals.
    #[serde(default)]
    pub notifications: NotificationsConfig,
    /// Which model does which job: sub-agents, compaction, page extraction,
    /// per agent role (see `crate::router`).
    #[serde(default)]
    pub router: RouterConfig,
    /// Watching a pull request's CI checks (`/ci`).
    #[serde(default)]
    pub ci: CiConfig,
}

/// Every provider id io knows.
pub const PROVIDER_IDS: &[&str] = &[
    "anthropic",
    "openai",
    "gemini",
    "groq",
    "ollama",
    "azure",
    "bedrock",
    "mistral",
    "deepseek",
    "openrouter",
    "xai",
    "opencode_go",
    "opencode_zen",
];

/// `[router]`: model specs (`provider/model`, `provider`, or a bare model on
/// the session's provider) for jobs that don't need the main model.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouterConfig {
    /// Every sub-agent `spawn_agent` starts, unless `agents` names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_agents: Option<String>,
    /// Summaries for `/compact` and auto-compaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact: Option<String>,
    /// `fetch` answering a `prompt` about a page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetch: Option<String>,
    /// Per agent id: sub-agents (`explore`, `review`, …) and full agents
    /// (`build`, `plan`, …).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub agents: std::collections::BTreeMap<String, String>,
}

/// `[ci]`: the CI watcher (`/ci`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiConfig {
    /// Start watching the branch's pull request after a `/pr` turn.
    #[serde(default = "default_true")]
    pub watch_after_pr: bool,
    /// Send the fix prompt as soon as checks fail, instead of leaving it in
    /// the input box.
    #[serde(default)]
    pub auto_fix: bool,
    /// Seconds between polls.
    #[serde(default = "default_ci_poll")]
    pub poll_seconds: u64,
    /// Give up watching after this long.
    #[serde(default = "default_ci_timeout")]
    pub timeout_minutes: u64,
}

fn default_ci_poll() -> u64 {
    30
}

fn default_ci_timeout() -> u64 {
    60
}

impl Default for CiConfig {
    fn default() -> Self {
        Self {
            watch_after_pr: true,
            auto_fix: false,
            poll_seconds: default_ci_poll(),
            timeout_minutes: default_ci_timeout(),
        }
    }
}

fn default_theme() -> String {
    "default".to_string()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProviderConfig {
    #[serde(default = "default_provider")]
    pub default: String,
    #[serde(default)]
    pub openai: Option<OpenAIConfig>,
    #[serde(default)]
    pub anthropic: Option<AnthropicConfig>,
    #[serde(default)]
    pub gemini: Option<GeminiConfig>,
    #[serde(default)]
    pub groq: Option<GroqConfig>,
    #[serde(default)]
    pub ollama: Option<OllamaConfig>,
    #[serde(default)]
    pub azure: Option<AzureConfig>,
    #[serde(default)]
    pub bedrock: Option<BedrockConfig>,
    #[serde(default)]
    pub mistral: Option<MistralConfig>,
    #[serde(default)]
    pub deepseek: Option<DeepSeekConfig>,
    #[serde(default)]
    pub openrouter: Option<OpenRouterConfig>,
    #[serde(default)]
    pub xai: Option<XAIConfig>,
    #[serde(default)]
    pub opencode_go: Option<OpenCodeGoConfig>,
    #[serde(default)]
    pub opencode_zen: Option<OpenCodeZenConfig>,
}

fn default_provider() -> String {
    "openai".to_string()
}

/// `spec` as (provider, model): `provider/model`, `provider`, or a bare
/// model (which may itself contain `/`, as OpenRouter names do) on
/// `current`.
pub fn split_model_spec(spec: &str, current: &str) -> (String, Option<String>) {
    let spec = spec.trim();
    if let Some((p, m)) = spec.split_once('/') {
        if PROVIDER_IDS.contains(&p) && !m.is_empty() {
            return (p.to_string(), Some(m.to_string()));
        }
    }
    if PROVIDER_IDS.contains(&spec) {
        return (spec.to_string(), None);
    }
    (current.to_string(), Some(spec.to_string()))
}

impl ProviderConfig {
    /// Set the model of `provider`'s section (Azure: its deployment),
    /// creating the section from defaults when absent.
    pub fn set_model(&mut self, provider: &str, model: String) {
        match provider {
            "openai" => self.openai.get_or_insert_with(Default::default).model = model,
            "anthropic" => self.anthropic.get_or_insert_with(Default::default).model = model,
            "gemini" => self.gemini.get_or_insert_with(Default::default).model = model,
            "groq" => self.groq.get_or_insert_with(Default::default).model = model,
            "ollama" => self.ollama.get_or_insert_with(Default::default).model = model,
            "azure" => self.azure.get_or_insert_with(Default::default).deployment = model,
            "bedrock" => self.bedrock.get_or_insert_with(Default::default).model = model,
            "mistral" => self.mistral.get_or_insert_with(Default::default).model = model,
            "deepseek" => self.deepseek.get_or_insert_with(Default::default).model = model,
            "openrouter" => self.openrouter.get_or_insert_with(Default::default).model = model,
            "xai" => self.xai.get_or_insert_with(Default::default).model = model,
            "opencode_go" => self.opencode_go.get_or_insert_with(Default::default).model = model,
            "opencode_zen" => self.opencode_zen.get_or_insert_with(Default::default).model = model,
            _ => {}
        }
    }

    /// Whether the provider is configured to authenticate via OAuth login
    /// instead of an API key.
    pub fn uses_oauth(&self, id: &str) -> bool {
        match id {
            "openai" => self
                .openai
                .as_ref()
                .is_some_and(|c| c.auth == AuthMethod::OAuth),
            "anthropic" => self
                .anthropic
                .as_ref()
                .is_some_and(|c| c.auth == AuthMethod::OAuth),
            _ => false,
        }
    }

    /// Configured `(api_key, api_key_env)` overrides for a provider id.
    /// This is the single place that maps provider ids to their config slots
    /// for credential lookup — keep new providers in sync here.
    pub fn key_overrides(&self, id: &str) -> (Option<String>, Option<String>) {
        macro_rules! kf {
            ($slot:expr) => {
                $slot
                    .as_ref()
                    .map(|c| (c.api_key.clone(), c.api_key_env.clone()))
                    .unwrap_or((None, None))
            };
        }
        match id {
            "openai" => kf!(self.openai),
            "anthropic" => kf!(self.anthropic),
            "gemini" => kf!(self.gemini),
            "groq" => kf!(self.groq),
            "azure" => kf!(self.azure),
            "mistral" => kf!(self.mistral),
            "deepseek" => kf!(self.deepseek),
            "openrouter" => kf!(self.openrouter),
            "xai" => kf!(self.xai),
            "opencode_go" => kf!(self.opencode_go),
            "opencode_zen" => kf!(self.opencode_zen),
            // ollama, bedrock — local/ambient credentials
            _ => (None, None),
        }
    }

    /// The configured model (deployment for Azure) for a provider id,
    /// falling back to that provider's default model when unconfigured.
    pub fn model_for(&self, id: &str) -> Option<String> {
        let model = match id {
            "openai" => self.openai.clone().unwrap_or_default().model,
            "anthropic" => self.anthropic.clone().unwrap_or_default().model,
            "gemini" => self.gemini.clone().unwrap_or_default().model,
            "groq" => self.groq.clone().unwrap_or_default().model,
            "ollama" => self.ollama.clone().unwrap_or_default().model,
            "azure" => self.azure.clone().unwrap_or_default().deployment,
            "bedrock" => self.bedrock.clone().unwrap_or_default().model,
            "mistral" => self.mistral.clone().unwrap_or_default().model,
            "deepseek" => self.deepseek.clone().unwrap_or_default().model,
            "openrouter" => self.openrouter.clone().unwrap_or_default().model,
            "xai" => self.xai.clone().unwrap_or_default().model,
            "opencode_go" => self.opencode_go.clone().unwrap_or_default().model,
            "opencode_zen" => self.opencode_zen.clone().unwrap_or_default().model,
            _ => return None,
        };
        Some(model)
    }

    /// Configured context-window override for a provider id, if any.
    pub fn context_window_for(&self, id: &str) -> Option<u64> {
        match id {
            "openai" => self.openai.as_ref()?.context_window,
            "anthropic" => self.anthropic.as_ref()?.context_window,
            "gemini" => self.gemini.as_ref()?.context_window,
            "groq" => self.groq.as_ref()?.context_window,
            "ollama" => self.ollama.as_ref()?.context_window,
            "azure" => self.azure.as_ref()?.context_window,
            "bedrock" => self.bedrock.as_ref()?.context_window,
            "mistral" => self.mistral.as_ref()?.context_window,
            "deepseek" => self.deepseek.as_ref()?.context_window,
            "openrouter" => self.openrouter.as_ref()?.context_window,
            "xai" => self.xai.as_ref()?.context_window,
            "opencode_go" => self.opencode_go.as_ref()?.context_window,
            "opencode_zen" => self.opencode_zen.as_ref()?.context_window,
            _ => None,
        }
    }

    /// Configured per-token pricing override for a provider id, if both the
    /// input and output rates are set. Takes precedence over the static
    /// pricing table in `pricing.rs`. Ollama has no slot for this — it's
    /// local/free and never billed.
    pub fn pricing_override_for(&self, id: &str) -> Option<ModelPricing> {
        macro_rules! pf {
            ($slot:expr) => {{
                let c = $slot.as_ref()?;
                (c.cost_input_per_1k, c.cost_output_per_1k)
            }};
        }
        let (input, output) = match id {
            "openai" => pf!(self.openai),
            "anthropic" => pf!(self.anthropic),
            "gemini" => pf!(self.gemini),
            "groq" => pf!(self.groq),
            "azure" => pf!(self.azure),
            "bedrock" => pf!(self.bedrock),
            "mistral" => pf!(self.mistral),
            "deepseek" => pf!(self.deepseek),
            "openrouter" => pf!(self.openrouter),
            "xai" => pf!(self.xai),
            "opencode_go" => pf!(self.opencode_go),
            "opencode_zen" => pf!(self.opencode_zen),
            _ => return None,
        };
        Some(ModelPricing::new(input?, output?))
    }

    /// Model id of the active (default) provider — used for display,
    /// pricing, and session metadata.
    pub fn active_model(&self) -> String {
        self.model_for(&self.default)
            .unwrap_or_else(|| self.default.clone())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenAIConfig {
    #[serde(default = "default_openai_model")]
    pub model: String,
    #[serde(default = "default_openai_base_url")]
    pub base_url: String,
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    /// Actual context window for this provider+model (tokens).
    /// When set, overrides the model-name-based guess in `context_window_for_model`.
    pub context_window: Option<u64>,
    /// Actual per-1K-token input/output pricing (USD) for this model.
    /// When both are set, overrides the static table in `pricing.rs`.
    pub cost_input_per_1k: Option<f64>,
    pub cost_output_per_1k: Option<f64>,
    /// Authentication method: API key (default) or OAuth subscription login.
    #[serde(default)]
    pub auth: AuthMethod,
}

impl Default for OpenAIConfig {
    fn default() -> Self {
        Self {
            model: default_openai_model(),
            base_url: default_openai_base_url(),
            api_key_env: None,
            api_key: None,
            context_window: None,
            cost_input_per_1k: None,
            cost_output_per_1k: None,
            auth: AuthMethod::ApiKey,
        }
    }
}

fn default_openai_model() -> String {
    "gpt-4o".to_string()
}
fn default_openai_base_url() -> String {
    "https://api.openai.com/v1".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnthropicConfig {
    #[serde(default = "default_anthropic_model")]
    pub model: String,
    #[serde(default = "default_anthropic_base_url")]
    pub base_url: String,
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    /// Actual context window for this model (tokens).
    /// When set, overrides the built-in model-name-based guess.
    pub context_window: Option<u64>,
    /// Actual per-1K-token input/output pricing (USD) for this model.
    /// When both are set, overrides the static table in `pricing.rs`.
    pub cost_input_per_1k: Option<f64>,
    pub cost_output_per_1k: Option<f64>,
    /// Authentication method: API key (default) or OAuth subscription login.
    #[serde(default)]
    pub auth: AuthMethod,
    /// Mark the tools, system prompt and conversation prefix as cacheable so
    /// repeated requests are billed at the (much lower) cache-read rate.
    /// On by default; turn off for proxies or models that reject
    /// `cache_control`.
    #[serde(default = "default_true")]
    pub prompt_cache: bool,
}

impl Default for AnthropicConfig {
    fn default() -> Self {
        Self {
            model: default_anthropic_model(),
            base_url: default_anthropic_base_url(),
            api_key_env: None,
            api_key: None,
            context_window: None,
            cost_input_per_1k: None,
            cost_output_per_1k: None,
            auth: AuthMethod::ApiKey,
            prompt_cache: true,
        }
    }
}

fn default_anthropic_model() -> String {
    "claude-sonnet-4-20250514".to_string()
}
fn default_anthropic_base_url() -> String {
    "https://api.anthropic.com/v1".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeminiConfig {
    #[serde(default = "default_gemini_model")]
    pub model: String,
    #[serde(default = "default_gemini_base_url")]
    pub base_url: String,
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    /// Actual context window for this model (tokens).
    /// When set, overrides the built-in model-name-based guess.
    pub context_window: Option<u64>,
    /// Actual per-1K-token input/output pricing (USD) for this model.
    /// When both are set, overrides the static table in `pricing.rs`.
    pub cost_input_per_1k: Option<f64>,
    pub cost_output_per_1k: Option<f64>,
}

impl Default for GeminiConfig {
    fn default() -> Self {
        Self {
            model: default_gemini_model(),
            base_url: default_gemini_base_url(),
            api_key_env: None,
            api_key: None,
            context_window: None,
            cost_input_per_1k: None,
            cost_output_per_1k: None,
        }
    }
}

fn default_gemini_model() -> String {
    "gemini-2.5-pro".to_string()
}
fn default_gemini_base_url() -> String {
    "https://generativelanguage.googleapis.com/v1beta".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroqConfig {
    #[serde(default = "default_groq_model")]
    pub model: String,
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    /// Actual context window for this model (tokens).
    /// When set, overrides the built-in model-name-based guess.
    pub context_window: Option<u64>,
    /// Actual per-1K-token input/output pricing (USD) for this model.
    /// When both are set, overrides the static table in `pricing.rs`.
    pub cost_input_per_1k: Option<f64>,
    pub cost_output_per_1k: Option<f64>,
}

impl Default for GroqConfig {
    fn default() -> Self {
        Self {
            model: default_groq_model(),
            api_key_env: None,
            api_key: None,
            context_window: None,
            cost_input_per_1k: None,
            cost_output_per_1k: None,
        }
    }
}

fn default_groq_model() -> String {
    "llama-3.3-70b-versatile".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OllamaConfig {
    #[serde(default = "default_ollama_model")]
    pub model: String,
    pub endpoint: Option<String>,
    /// Actual context window for this model (tokens).
    /// When set, overrides the built-in model-name-based guess.
    pub context_window: Option<u64>,
}

impl Default for OllamaConfig {
    fn default() -> Self {
        Self {
            model: default_ollama_model(),
            endpoint: None,
            context_window: None,
        }
    }
}

fn default_ollama_model() -> String {
    "llama3.2".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AzureConfig {
    #[serde(default = "default_azure_deployment")]
    pub deployment: String,
    #[serde(default = "default_azure_api_version")]
    pub api_version: String,
    pub endpoint: Option<String>,
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    /// Actual context window for this model (tokens).
    /// When set, overrides the built-in model-name-based guess.
    pub context_window: Option<u64>,
    /// Actual per-1K-token input/output pricing (USD) for this model.
    /// When both are set, overrides the static table in `pricing.rs`.
    pub cost_input_per_1k: Option<f64>,
    pub cost_output_per_1k: Option<f64>,
}

impl Default for AzureConfig {
    fn default() -> Self {
        Self {
            deployment: default_azure_deployment(),
            api_version: default_azure_api_version(),
            endpoint: None,
            api_key_env: None,
            api_key: None,
            context_window: None,
            cost_input_per_1k: None,
            cost_output_per_1k: None,
        }
    }
}

fn default_azure_deployment() -> String {
    "gpt-4o".to_string()
}
fn default_azure_api_version() -> String {
    "2024-12-01-preview".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BedrockConfig {
    #[serde(default = "default_bedrock_model")]
    pub model: String,
    pub region: Option<String>,
    /// Actual context window for this model (tokens).
    /// When set, overrides the built-in model-name-based guess.
    pub context_window: Option<u64>,
    /// Actual per-1K-token input/output pricing (USD) for this model.
    /// When both are set, overrides the static table in `pricing.rs`.
    pub cost_input_per_1k: Option<f64>,
    pub cost_output_per_1k: Option<f64>,
}

impl Default for BedrockConfig {
    fn default() -> Self {
        Self {
            model: default_bedrock_model(),
            region: None,
            context_window: None,
            cost_input_per_1k: None,
            cost_output_per_1k: None,
        }
    }
}

fn default_bedrock_model() -> String {
    "amazon.nova-pro-v1:0".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MistralConfig {
    #[serde(default = "default_mistral_model")]
    pub model: String,
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    /// Actual context window for this model (tokens).
    /// When set, overrides the built-in model-name-based guess.
    pub context_window: Option<u64>,
    /// Actual per-1K-token input/output pricing (USD) for this model.
    /// When both are set, overrides the static table in `pricing.rs`.
    pub cost_input_per_1k: Option<f64>,
    pub cost_output_per_1k: Option<f64>,
}

impl Default for MistralConfig {
    fn default() -> Self {
        Self {
            model: default_mistral_model(),
            api_key_env: None,
            api_key: None,
            context_window: None,
            cost_input_per_1k: None,
            cost_output_per_1k: None,
        }
    }
}

fn default_mistral_model() -> String {
    "mistral-large-latest".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeepSeekConfig {
    #[serde(default = "default_deepseek_model")]
    pub model: String,
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    /// Actual context window for this model (tokens).
    /// When set, overrides the built-in model-name-based guess.
    pub context_window: Option<u64>,
    /// Actual per-1K-token input/output pricing (USD) for this model.
    /// When both are set, overrides the static table in `pricing.rs`.
    pub cost_input_per_1k: Option<f64>,
    pub cost_output_per_1k: Option<f64>,
}

impl Default for DeepSeekConfig {
    fn default() -> Self {
        Self {
            model: default_deepseek_model(),
            api_key_env: None,
            api_key: None,
            context_window: None,
            cost_input_per_1k: None,
            cost_output_per_1k: None,
        }
    }
}

fn default_deepseek_model() -> String {
    "deepseek-chat".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenRouterConfig {
    #[serde(default = "default_openrouter_model")]
    pub model: String,
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    /// Actual context window for this model (tokens).
    /// When set, overrides the built-in model-name-based guess.
    pub context_window: Option<u64>,
    /// Actual per-1K-token input/output pricing (USD) for this model.
    /// When both are set, overrides the static table in `pricing.rs`.
    pub cost_input_per_1k: Option<f64>,
    pub cost_output_per_1k: Option<f64>,
}

impl Default for OpenRouterConfig {
    fn default() -> Self {
        Self {
            model: default_openrouter_model(),
            api_key_env: None,
            api_key: None,
            context_window: None,
            cost_input_per_1k: None,
            cost_output_per_1k: None,
        }
    }
}

fn default_openrouter_model() -> String {
    "openai/gpt-4o".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XAIConfig {
    #[serde(default = "default_xai_model")]
    pub model: String,
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    /// Actual context window for this model (tokens).
    /// When set, overrides the built-in model-name-based guess.
    pub context_window: Option<u64>,
    /// Actual per-1K-token input/output pricing (USD) for this model.
    /// When both are set, overrides the static table in `pricing.rs`.
    pub cost_input_per_1k: Option<f64>,
    pub cost_output_per_1k: Option<f64>,
}

impl Default for XAIConfig {
    fn default() -> Self {
        Self {
            model: default_xai_model(),
            api_key_env: None,
            api_key: None,
            context_window: None,
            cost_input_per_1k: None,
            cost_output_per_1k: None,
        }
    }
}

fn default_xai_model() -> String {
    "grok-3-beta".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenCodeGoConfig {
    #[serde(default = "default_opencode_go_model")]
    pub model: String,
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    /// Actual context window for this model (tokens).
    /// When set, overrides the built-in model-name-based guess.
    pub context_window: Option<u64>,
    /// Actual per-1K-token input/output pricing (USD) for this model.
    /// When both are set, overrides the static table in `pricing.rs`.
    pub cost_input_per_1k: Option<f64>,
    pub cost_output_per_1k: Option<f64>,
}

impl Default for OpenCodeGoConfig {
    fn default() -> Self {
        Self {
            model: default_opencode_go_model(),
            api_key_env: None,
            api_key: None,
            context_window: None,
            cost_input_per_1k: None,
            cost_output_per_1k: None,
        }
    }
}

fn default_opencode_go_model() -> String {
    "deepseek-v3".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenCodeZenConfig {
    #[serde(default = "default_opencode_zen_model")]
    pub model: String,
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    /// Actual context window for this model (tokens).
    /// When set, overrides the built-in model-name-based guess.
    pub context_window: Option<u64>,
    /// Actual per-1K-token input/output pricing (USD) for this model.
    /// When both are set, overrides the static table in `pricing.rs`.
    pub cost_input_per_1k: Option<f64>,
    pub cost_output_per_1k: Option<f64>,
}

impl Default for OpenCodeZenConfig {
    fn default() -> Self {
        Self {
            model: default_opencode_zen_model(),
            api_key_env: None,
            api_key: None,
            context_window: None,
            cost_input_per_1k: None,
            cost_output_per_1k: None,
        }
    }
}

fn default_opencode_zen_model() -> String {
    "opencode/deepseek-v3".to_string()
}

/// How a provider authenticates: a traditional API key, or an OAuth login
/// (OpenAI ChatGPT / Anthropic Claude subscription).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuthMethod {
    #[default]
    #[serde(rename = "api_key")]
    ApiKey,
    #[serde(rename = "oauth")]
    OAuth,
}

// ── Session / Permission configs ──────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionConfig {
    #[serde(default = "default_true")]
    pub auto_compact: bool,
    #[serde(default = "default_true")]
    pub memory_enabled: bool,
    #[serde(default = "default_max_turns")]
    pub max_turns: usize,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    /// Give the model a map of the symbols each source file defines (see
    /// `crate::repomap`) along with the memory files. Off by default: it
    /// costs about 2K tokens of context.
    #[serde(default)]
    pub repo_map: bool,
}

fn default_true() -> bool {
    true
}
fn default_max_turns() -> usize {
    100
}
fn default_max_tokens() -> u32 {
    16384
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionConfig {
    #[serde(default = "default_permission_mode")]
    pub default: String,
    #[serde(default)]
    pub allowed_commands: Vec<String>,
    #[serde(default)]
    pub denied_commands: Vec<String>,
    /// Opt-in lenience: in `agent` mode, read-only network fetches that only
    /// write to stdout (`curl URL`, `wget -O- URL`) run without prompting.
    /// File-writing, upload, and custom-method network commands still prompt.
    /// Defaults to false so network egress stays gated unless the user opts in.
    #[serde(default)]
    pub allow_network_fetch: bool,
}

fn default_permission_mode() -> String {
    "agent".to_string()
}

/// Smallest budget accepted for extended thinking (the Anthropic minimum).
pub const MIN_THINKING_BUDGET: u32 = 1024;
/// Token budgets for the thinking keywords and the `/think` presets.
pub const THINK_BUDGET_BASIC: u32 = 4_000;
pub const THINK_BUDGET_HARD: u32 = 10_000;
pub const THINK_BUDGET_MAX: u32 = 31_999;

/// Extended-thinking settings (`[thinking]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThinkingConfig {
    /// Think before answering on every turn.
    #[serde(default)]
    pub enabled: bool,
    /// Token budget for the reasoning when `enabled`.
    #[serde(default = "default_thinking_budget")]
    pub budget_tokens: u32,
    /// Let `think` / `think hard` / `ultrathink` in a prompt switch thinking
    /// on for that turn, even when `enabled` is false.
    #[serde(default = "default_true")]
    pub keywords: bool,
}

/// `[security]`: what io does with what tools see and do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecurityConfig {
    /// Hide credentials found in tool output from the model, the session
    /// database and the audit log (see `crate::redact`).
    #[serde(default = "default_true")]
    pub redact_secrets: bool,
    /// Record every tool call in `~/.io/audit.jsonl` (see `crate::audit`).
    #[serde(default = "default_true")]
    pub audit_log: bool,
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            redact_secrets: true,
            audit_log: true,
        }
    }
}

/// `[notifications]`: tell the user when a long turn ends or a tool call
/// waits for approval while the terminal isn't focused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationsConfig {
    /// A desktop notification (osascript / notify-send, else the terminal's).
    #[serde(default = "default_true")]
    pub desktop: bool,
    /// A URL to POST a JSON description of the event to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook: Option<String>,
    /// Turns shorter than this never notify.
    #[serde(default = "default_notify_seconds")]
    pub min_seconds: u64,
}

fn default_notify_seconds() -> u64 {
    30
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        Self {
            desktop: true,
            webhook: None,
            min_seconds: default_notify_seconds(),
        }
    }
}

impl SecurityConfig {
    /// Make these settings take effect for the whole process.
    pub fn apply(&self) {
        crate::redact::set_enabled(self.redact_secrets);
        crate::audit::set_path(if self.audit_log {
            crate::audit::default_path()
        } else {
            None
        });
    }
}

fn default_thinking_budget() -> u32 {
    8_000
}

impl Default for ThinkingConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            budget_tokens: default_thinking_budget(),
            keywords: true,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            provider: ProviderConfig {
                default: default_provider(),
                openai: Some(OpenAIConfig::default()),
                anthropic: Some(AnthropicConfig::default()),
                gemini: Some(GeminiConfig::default()),
                groq: None,
                ollama: None,
                azure: None,
                bedrock: None,
                mistral: None,
                deepseek: None,
                openrouter: None,
                xai: None,
                opencode_go: None,
                opencode_zen: None,
            },
            session: SessionConfig::default(),
            permissions: PermissionConfig::default(),
            theme: default_theme(),
            hooks: crate::hooks::HooksConfig::default(),
            thinking: ThinkingConfig::default(),
            security: SecurityConfig::default(),
            notifications: NotificationsConfig::default(),
            router: RouterConfig::default(),
            ci: CiConfig::default(),
        }
    }
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            auto_compact: true,
            memory_enabled: true,
            max_turns: 100,
            max_tokens: 16384,
            repo_map: false,
        }
    }
}

impl Default for PermissionConfig {
    fn default() -> Self {
        Self {
            default: default_permission_mode(),
            allowed_commands: Vec::new(),
            denied_commands: Vec::new(),
            allow_network_fetch: false,
        }
    }
}

impl Config {
    /// Point the session at `spec`: `provider/model`, a provider id (its
    /// configured model), or a bare model name on the current provider.
    pub fn apply_model_spec(&mut self, spec: &str) {
        let (provider, model) = split_model_spec(spec, &self.provider.default);
        self.provider.default = provider.clone();
        if let Some(m) = model {
            self.provider.set_model(&provider, m);
        }
    }

    pub fn load() -> anyhow::Result<Self> {
        let config_path = Self::config_path();
        if config_path.exists() {
            let contents = std::fs::read_to_string(&config_path)?;
            Self::load_with_schema_upgrade(&config_path, &contents)
        } else {
            let cfg = Config::default();
            cfg.save()?;
            Ok(cfg)
        }
    }

    /// Deserialize a config file, rewriting it in place when it lags the
    /// current schema.
    ///
    /// When the file is missing keys the current `Config` knows about (for
    /// example after an upgrade added a new option like
    /// `permissions.allow_network_fetch`), the file is rewritten with the
    /// missing keys filled in from the defaults — while preserving every
    /// existing value, including inline `api_key` entries.
    ///
    /// This is strictly additive: unknown keys and comments are left alone
    /// when there is no drift, and nothing the user wrote is ever overwritten
    /// or removed. OAuth tokens (`~/.io/oauth.toml`) and the key store
    /// (`~/.io/keys.toml`) live in separate files and are never touched.
    ///
    /// Optional provider sections the file does not contain are not
    /// resurrected: a missing `[provider.groq]` means "not configured", not
    /// "use defaults". Existing sections do get new fields merged in.
    fn load_with_schema_upgrade(path: &std::path::Path, contents: &str) -> anyhow::Result<Self> {
        let config: Config = toml::from_str(contents)?;
        let original: toml::Table = contents.parse()?;
        let mut merged = original.clone();

        let mut defaults: toml::Table =
            toml::from_str(&toml::to_string_pretty(&Config::default())?)?;
        // Never resurrect optional provider slots the user omitted.
        if let Some(toml::Value::Table(def_provider)) = defaults.get_mut("provider") {
            let present = original
                .get("provider")
                .and_then(toml::Value::as_table)
                .map(|t| t.keys().cloned().collect::<Vec<_>>())
                .unwrap_or_default();
            def_provider.retain(|key, _| key == "default" || present.iter().any(|k| k == key));
        }

        merge_missing(&mut merged, &defaults);
        if merged != original {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, toml::to_string_pretty(&merged)?)?;
        }
        Ok(config)
    }

    pub fn config_path() -> PathBuf {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("~"))
            .join(".io")
            .join("config.toml")
    }

    pub fn project_config_path(project_root: &std::path::Path) -> PathBuf {
        project_root.join(".io").join("config.toml")
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let contents = toml::to_string_pretty(self)?;
        std::fs::write(&path, contents)?;
        Ok(())
    }
}

/// Recursively insert keys from `defaults` that `raw` is missing. Existing
/// values — api keys, provider settings, whatever the user has — always win.
fn merge_missing(raw: &mut toml::Table, defaults: &toml::Table) {
    for (key, default_val) in defaults {
        match (raw.get_mut(key), default_val) {
            (Some(toml::Value::Table(raw_table)), toml::Value::Table(default_table)) => {
                merge_missing(raw_table, default_table);
            }
            (None, value) => {
                raw.insert(key.clone(), value.clone());
            }
            _ => {}
        }
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct KeyStore(std::collections::HashMap<String, String>);

impl KeyStore {
    pub fn load() -> Self {
        let path = Self::path();
        if path.exists() {
            std::fs::read_to_string(&path)
                .ok()
                .and_then(|s| toml::from_str(&s).ok())
                .unwrap_or_default()
        } else {
            Self::default()
        }
    }

    pub fn path() -> PathBuf {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("~"))
            .join(".io")
            .join("keys.toml")
    }

    pub fn get(&self, provider: &str) -> Option<&str> {
        self.0.get(provider).map(String::as_str)
    }

    pub fn set(&mut self, provider: &str, key: String) {
        self.0.insert(provider.to_string(), key);
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = Self::path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let contents = toml::to_string_pretty(self)?;
        std::fs::write(&path, &contents)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let config = Config::default();
        assert_eq!(config.provider.default, "openai");
        assert!(config.provider.openai.is_some());
        assert!(config.session.auto_compact);
    }

    #[test]
    fn test_config_roundtrip() {
        let config = Config::default();
        let toml_str = toml::to_string_pretty(&config).unwrap();
        let parsed: Config = toml::from_str(&toml_str).unwrap();
        assert_eq!(parsed.provider.default, config.provider.default);
    }

    #[test]
    fn test_auth_method_serde_and_default() {
        #[derive(Serialize, Deserialize)]
        struct Wrap {
            auth: AuthMethod,
        }
        assert_eq!(AuthMethod::default(), AuthMethod::ApiKey);
        assert_eq!(
            toml::to_string(&Wrap {
                auth: AuthMethod::OAuth
            })
            .unwrap(),
            "auth = \"oauth\"\n"
        );
        assert_eq!(
            toml::from_str::<Wrap>("auth = \"oauth\"").unwrap().auth,
            AuthMethod::OAuth
        );
    }

    #[test]
    fn test_uses_oauth() {
        let mut config = Config::default();
        assert!(!config.provider.uses_oauth("openai"));
        config.provider.openai.as_mut().unwrap().auth = AuthMethod::OAuth;
        assert!(config.provider.uses_oauth("openai"));
        assert!(!config.provider.uses_oauth("anthropic"));
    }

    // ── Schema-upgrade rewrite tests ──────────────────────────────────────────

    /// Unique temp config path per test (parallel-safe, cleaned up by caller).
    fn temp_config_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("io-config-{name}-{}.toml", std::process::id()))
    }

    #[test]
    fn schema_upgrade_adds_missing_keys_and_keeps_values() {
        let path = temp_config_path("upgrade");
        let contents = r#"
            [provider]
            default = "anthropic"

            [provider.anthropic]
            model = "claude-sonnet-4-20250514"
            api_key = "sk-ant-inline-test"

            [session]
            auto_compact = true
            max_turns = 50
        "#;
        std::fs::write(&path, contents).unwrap();

        let config = Config::load_with_schema_upgrade(&path, contents).unwrap();

        // New schema keys come in with defaults.
        assert_eq!(config.permissions.default, "agent");
        assert!(!config.permissions.allow_network_fetch);
        assert_eq!(config.theme, "default");
        // Existing values are preserved.
        assert_eq!(config.provider.default, "anthropic");
        assert_eq!(
            config
                .provider
                .anthropic
                .as_ref()
                .unwrap()
                .api_key
                .as_deref(),
            Some("sk-ant-inline-test")
        );
        assert_eq!(config.session.max_turns, 50);

        assert!(!config.session.repo_map);

        // The file on disk was rewritten to the current schema…
        let rewritten = std::fs::read_to_string(&path).unwrap();
        assert!(rewritten.contains("allow_network_fetch = false"));
        assert!(rewritten.contains("repo_map = false"));
        assert!(rewritten.contains("theme = \"default\""));
        // …and the inline api key survived the rewrite.
        assert!(rewritten.contains("api_key = \"sk-ant-inline-test\""));

        // A second load of the migrated file is a no-op rewrite.
        let _ = Config::load_with_schema_upgrade(&path, &rewritten).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), rewritten);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn schema_upgrade_adds_prompt_cache_and_hooks_without_touching_user_values() {
        let path = temp_config_path("cache-hooks");
        let contents = r#"
            [provider]
            default = "anthropic"

            [provider.anthropic]
            model = "claude-sonnet-4-20250514"
        "#;
        std::fs::write(&path, contents).unwrap();

        let config = Config::load_with_schema_upgrade(&path, contents).unwrap();
        assert!(config.provider.anthropic.as_ref().unwrap().prompt_cache);
        assert!(config.hooks.pre_tool_use.is_empty());

        let rewritten = std::fs::read_to_string(&path).unwrap();
        assert!(rewritten.contains("prompt_cache = true"));
        assert!(rewritten.contains("[hooks]"));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn hooks_and_prompt_cache_parse_from_a_user_config() {
        let config: Config = toml::from_str(
            r#"
            [provider.anthropic]
            prompt_cache = false

            [[hooks.pre_tool_use]]
            matcher = "bash"
            command = "./guard.sh"

            [[hooks.stop]]
            command = "echo done"
            "#,
        )
        .unwrap();
        assert!(!config.provider.anthropic.as_ref().unwrap().prompt_cache);
        assert_eq!(config.hooks.pre_tool_use[0].command, "./guard.sh");
        assert_eq!(config.hooks.stop.len(), 1);
        assert!(config.hooks.post_tool_use.is_empty());
    }

    #[test]
    fn config_with_hooks_survives_a_save_roundtrip() {
        let mut config = Config::default();
        config.hooks.post_tool_use.push(crate::hooks::HookEntry {
            matcher: Some("write|edit".to_string()),
            command: "cargo fmt".to_string(),
            timeout_ms: Some(5000),
        });
        let parsed: Config = toml::from_str(&toml::to_string_pretty(&config).unwrap()).unwrap();
        assert_eq!(parsed.hooks, config.hooks);
    }

    #[test]
    fn schema_upgrade_does_not_resurrect_omitted_providers() {
        let path = temp_config_path("noresurrect");
        let contents = r#"
            [provider]
            default = "groq"

            [provider.groq]
            model = "llama-3.3-70b-versatile"
        "#;
        std::fs::write(&path, contents).unwrap();

        let config = Config::load_with_schema_upgrade(&path, contents).unwrap();
        assert!(config.provider.openai.is_none());
        assert!(config.provider.groq.is_some());
        assert_eq!(config.provider.default, "groq");

        let rewritten = std::fs::read_to_string(&path).unwrap();
        assert!(!rewritten.contains("[provider.openai]"));
        assert!(rewritten.contains("[provider.groq]"));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn schema_upgrade_is_strictly_additive_and_preserves_unknown_keys() {
        let path = temp_config_path("additive");
        let contents = "future_option = \"keep me\"\n[permissions]\ndefault = \"prompt\"\n";
        std::fs::write(&path, contents).unwrap();

        let config = Config::load_with_schema_upgrade(&path, contents).unwrap();
        assert_eq!(config.permissions.default, "prompt");

        let rewritten = std::fs::read_to_string(&path).unwrap();
        // Unknown keys survive and are not clobbered by the rewrite.
        assert!(rewritten.contains("future_option = \"keep me\""));
        assert!(rewritten.contains("allow_network_fetch = false"));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn schema_upgrade_current_schema_is_not_rewritten() {
        let path = temp_config_path("current");
        let mut config = Config::default();
        config.permissions.default = "agent".to_string();
        config.permissions.allow_network_fetch = true;
        config.permissions.allowed_commands = vec!["git".to_string(), "curl".to_string()];
        let mut contents = toml::to_string_pretty(&config).unwrap();
        // A comment serialization would drop — proof the file was not rewritten.
        contents = format!("# user comment\n{contents}");
        std::fs::write(&path, &contents).unwrap();

        let _ = Config::load_with_schema_upgrade(&path, &contents).unwrap();
        // No drift → no rewrite, comment preserved byte-for-byte.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), contents);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn schema_upgrade_malformed_config_errors_without_rewriting() {
        let path = temp_config_path("malformed");
        let contents = "this is not = [valid toml";
        std::fs::write(&path, contents).unwrap();

        assert!(Config::load_with_schema_upgrade(&path, contents).is_err());
        // The broken file is left untouched — never destroyed.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), contents);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn schema_upgrade_never_touches_keys_or_oauth_files() {
        // Migration writes only the config file; sibling key/oauth stores
        // (separate files with their own 0600 handling) must be untouched.
        let path = temp_config_path("siblings");
        let keys_path = std::env::temp_dir().join(format!(
            "io-config-siblings-{}-keys.toml",
            std::process::id()
        ));
        let oauth_path = std::env::temp_dir().join(format!(
            "io-config-siblings-{}-oauth.toml",
            std::process::id()
        ));
        std::fs::write(&keys_path, "openai = \"sk-sibling-key\"\n").unwrap();
        std::fs::write(&oauth_path, "[tokens]\nopenai = {}\n").unwrap();

        let contents = "[permissions]\ndefault = \"prompt\"\n";
        std::fs::write(&path, contents).unwrap();
        let _ = Config::load_with_schema_upgrade(&path, contents).unwrap();

        assert_eq!(
            std::fs::read_to_string(&keys_path).unwrap(),
            "openai = \"sk-sibling-key\"\n"
        );
        assert_eq!(
            std::fs::read_to_string(&oauth_path).unwrap(),
            "[tokens]\nopenai = {}\n"
        );

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&keys_path);
        let _ = std::fs::remove_file(&oauth_path);
    }

    #[test]
    fn thinking_defaults_to_off_with_keywords_on() {
        let t = Config::default().thinking;
        assert!(!t.enabled);
        assert!(t.keywords);
        assert_eq!(t.budget_tokens, 8_000);
    }

    #[test]
    fn schema_upgrade_adds_the_thinking_table_without_touching_user_values() {
        let path = temp_config_path("thinking");
        let contents = "[permissions]\ndefault = \"prompt\"\n";
        std::fs::write(&path, contents).unwrap();

        let config = Config::load_with_schema_upgrade(&path, contents).unwrap();
        assert_eq!(config.thinking, ThinkingConfig::default());
        assert_eq!(config.permissions.default, "prompt");

        let rewritten = std::fs::read_to_string(&path).unwrap();
        assert!(rewritten.contains("[thinking]"));
        assert!(rewritten.contains("budget_tokens = 8000"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn thinking_parses_from_a_user_config_and_partial_tables_fill_defaults() {
        let config: Config =
            toml::from_str("[thinking]\nenabled = true\nbudget_tokens = 12000\n").unwrap();
        assert!(config.thinking.enabled);
        assert_eq!(config.thinking.budget_tokens, 12_000);
        assert!(config.thinking.keywords, "unset keys keep their defaults");
    }
}
