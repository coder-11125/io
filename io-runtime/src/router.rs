//! Model routing: cheaper or faster models for the jobs that don't need the
//! session's main model.
//!
//! `[router]` in the config names a model spec per job:
//!
//! ```toml
//! [router]
//! sub_agents = "anthropic/claude-haiku-4-5"   # every spawn_agent sub-agent
//! compact = "claude-haiku-4-5"                # /compact and auto-compaction
//! fetch = "groq/llama-3.3-70b-versatile"      # fetch's prompt over a page
//!
//! [router.agents]
//! explore = "gemini/gemini-2.5-flash"         # one sub-agent
//! plan = "anthropic/claude-opus-4-1"          # a full agent (Tab, /agent)
//! ```
//!
//! A spec is `provider/model`, a provider id (its configured model), or a
//! bare model on the session's provider (see
//! [`crate::config::split_model_spec`]). Keys come from the usual places.
//!
//! For a sub-agent the order is: `[router.agents]`, then the agent file's
//! own `model:`, then `sub_agents`, then the parent's model. An agent file
//! may only pick a model on the session's provider (its `model:` is always
//! read as a bare model name), so a repository's agent can't send the code
//! to another provider; switching providers takes the user's own config.
//!
//! Providers are created on first use and cached. A spec that can't be
//! turned into a provider falls back to the main model with a warning in
//! the log; `/status` lists the routes and any that fail.

use crate::config::{Config, KeyStore};
use crate::provider::CompletionModel;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// A model to send a job to.
#[derive(Clone)]
pub struct Route {
    pub provider: Arc<dyn CompletionModel>,
    pub provider_id: String,
    pub model_id: String,
}

impl std::fmt::Debug for Route {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Route({}/{})", self.provider_id, self.model_id)
    }
}

/// Which job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Job {
    Compact,
    Fetch,
}

/// Builds a provider for a config (`create_provider` outside tests).
type MakeProvider =
    dyn Fn(&Config, &KeyStore) -> anyhow::Result<Arc<dyn CompletionModel>> + Send + Sync;

/// Builds and caches [`Route`]s from `[router]`.
pub struct Router {
    config: Config,
    keys: KeyStore,
    cache: Mutex<HashMap<String, Route>>,
    /// Builds a provider from a config; `create_provider` outside tests.
    make: Box<MakeProvider>,
}

impl std::fmt::Debug for Router {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Router")
            .field("routes", &self.config.router)
            .finish()
    }
}

impl Router {
    /// A router for the session described by `config` (its provider and
    /// model are the session's), using `keys` for credentials.
    pub fn new(config: &Config, keys: KeyStore) -> Self {
        Self::with_factory(config, keys, crate::provider::create_provider)
    }

    pub fn with_factory(
        config: &Config,
        keys: KeyStore,
        make: impl Fn(&Config, &KeyStore) -> anyhow::Result<Arc<dyn CompletionModel>>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self {
            config: config.clone(),
            keys,
            cache: Mutex::new(HashMap::new()),
            make: Box::new(make),
        }
    }

    /// The session's provider id.
    pub fn session_provider(&self) -> &str {
        &self.config.provider.default
    }

    /// The (provider, model) `spec` names.
    pub fn target(&self, spec: &str) -> (String, String) {
        let mut config = self.config.clone();
        config.apply_model_spec(spec);
        let model = config.provider.active_model();
        (config.provider.default, model)
    }

    /// A route for `spec`, built once and cached.
    pub fn resolve(&self, spec: &str) -> anyhow::Result<Route> {
        let spec = spec.trim();
        if spec.is_empty() {
            anyhow::bail!("empty model spec");
        }
        if let Some(r) = self.cache.lock().unwrap().get(spec) {
            return Ok(r.clone());
        }
        let mut config = self.config.clone();
        config.apply_model_spec(spec);
        let provider =
            (self.make)(&config, &self.keys).map_err(|e| anyhow::anyhow!("model `{spec}`: {e}"))?;
        let route = Route {
            provider,
            provider_id: config.provider.default.clone(),
            model_id: config.provider.active_model(),
        };
        self.cache
            .lock()
            .unwrap()
            .insert(spec.to_string(), route.clone());
        Ok(route)
    }

    /// The spec a sub-agent runs on, and where it came from, or `None` for
    /// the parent's model. `agent_model` is the agent file's `model:`,
    /// which only ever names a model on the session's provider.
    pub fn sub_agent_spec(
        &self,
        id: &str,
        agent_model: Option<&str>,
    ) -> Option<(String, &'static str)> {
        if let Some(spec) = self.config.router.agents.get(id) {
            return Some((spec.clone(), "router.agents"));
        }
        if let Some(model) = agent_model.map(str::trim).filter(|m| !m.is_empty()) {
            // Never a provider switch: `provider/` is forced to the session's.
            return Some((format!("{}/{model}", self.session_provider()), "agent file"));
        }
        self.config
            .router
            .sub_agents
            .clone()
            .map(|s| (s, "router.sub_agents"))
    }

    /// The route for a sub-agent (see [`sub_agent_spec`](Self::sub_agent_spec)).
    pub fn for_sub_agent(&self, id: &str, agent_model: Option<&str>) -> Option<Route> {
        let (spec, from) = self.sub_agent_spec(id, agent_model)?;
        self.resolve(&spec)
            .map_err(|e| {
                tracing::warn!("{from} route for sub-agent {id}: {e}; using the main model")
            })
            .ok()
    }

    /// The route for `job`, if one is configured and works.
    pub fn for_job(&self, job: Job) -> Option<Route> {
        let spec = match job {
            Job::Compact => self.config.router.compact.as_ref(),
            Job::Fetch => self.config.router.fetch.as_ref(),
        }?;
        self.resolve(spec)
            .map_err(|e| tracing::warn!("{job:?} route: {e}; using the main model"))
            .ok()
    }

    /// One line per configured route for `/status`: `job → provider/model`,
    /// or the error that keeps it from working.
    pub fn describe(&self) -> Vec<String> {
        let r = &self.config.router;
        let mut jobs: Vec<(String, &String)> = Vec::new();
        if let Some(s) = &r.sub_agents {
            jobs.push(("sub-agents".into(), s));
        }
        for (id, s) in &r.agents {
            jobs.push((format!("agent {id}"), s));
        }
        if let Some(s) = &r.compact {
            jobs.push(("compact".into(), s));
        }
        if let Some(s) = &r.fetch {
            jobs.push(("fetch".into(), s));
        }
        jobs.into_iter()
            .map(|(job, spec)| match self.resolve(spec) {
                Ok(route) => format!("{job} → {}/{}", route.provider_id, route.model_id),
                Err(e) => format!("{job} → {spec} (not usable: {e})"),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::{CompletionRequest, CompletionResponse, StreamEvent};

    #[derive(Debug)]
    struct Named(&'static str);

    #[async_trait::async_trait]
    impl CompletionModel for Named {
        fn provider_name(&self) -> &'static str {
            self.0
        }
        async fn complete(&self, _: CompletionRequest) -> anyhow::Result<CompletionResponse> {
            anyhow::bail!("not used")
        }
        async fn complete_stream(
            &self,
            _: CompletionRequest,
        ) -> anyhow::Result<tokio::sync::mpsc::Receiver<anyhow::Result<StreamEvent>>> {
            anyhow::bail!("not used")
        }
    }

    fn config() -> Config {
        let mut c = Config::default();
        c.provider.default = "anthropic".into();
        c.provider.set_model("anthropic", "claude-main".into());
        c
    }

    fn router(c: &Config, made: Arc<Mutex<usize>>) -> Router {
        Router::with_factory(c, KeyStore::default(), move |c, _| {
            if c.provider.default == "azure" {
                anyhow::bail!("no endpoint");
            }
            *made.lock().unwrap() += 1;
            let leaked: &'static str = Box::leak(c.provider.default.clone().into_boxed_str());
            Ok(Arc::new(Named(leaked)) as Arc<dyn CompletionModel>)
        })
    }

    #[test]
    fn specs_name_a_provider_a_model_or_both() {
        let r = router(&config(), Default::default());
        assert_eq!(
            r.target("claude-small"),
            ("anthropic".into(), "claude-small".into())
        );
        assert_eq!(r.target("groq/llama-3"), ("groq".into(), "llama-3".into()));
        let (p, _) = r.target("gemini");
        assert_eq!(p, "gemini");
        // OpenRouter-style names stay whole on the current provider.
        assert_eq!(
            r.target("meta-llama/llama-3"),
            ("anthropic".into(), "meta-llama/llama-3".into())
        );
        assert_eq!(
            r.target("openrouter/meta-llama/llama-3"),
            ("openrouter".into(), "meta-llama/llama-3".into())
        );
    }

    #[test]
    fn sub_agents_prefer_config_then_their_file_then_the_default() {
        let mut c = config();
        c.router.sub_agents = Some("claude-small".into());
        c.router
            .agents
            .insert("explore".into(), "groq/llama-3".into());
        let r = router(&c, Default::default());
        let route = r.for_sub_agent("explore", Some("ignored")).unwrap();
        assert_eq!(
            (route.provider_id.as_str(), route.model_id.as_str()),
            ("groq", "llama-3")
        );
        // An agent file's model stays on the session's provider, even when it
        // names another one.
        let route = r.for_sub_agent("review", Some("openai/gpt-x")).unwrap();
        assert_eq!(
            (route.provider_id.as_str(), route.model_id.as_str()),
            ("anthropic", "openai/gpt-x")
        );
        let route = r.for_sub_agent("docs", None).unwrap();
        assert_eq!(route.model_id, "claude-small");
        assert!(router(&config(), Default::default())
            .for_sub_agent("docs", None)
            .is_none());
    }

    #[test]
    fn routes_are_cached_and_failures_fall_back() {
        let made = Arc::new(Mutex::new(0));
        let mut c = config();
        c.router.compact = Some("claude-small".into());
        c.router.fetch = Some("azure/dep".into());
        let r = router(&c, made.clone());
        assert_eq!(r.for_job(Job::Compact).unwrap().model_id, "claude-small");
        r.for_job(Job::Compact).unwrap();
        assert_eq!(*made.lock().unwrap(), 1, "built once");
        assert!(r.for_job(Job::Fetch).is_none(), "a broken route falls back");
        let lines = r.describe();
        assert_eq!(lines[0], "compact → anthropic/claude-small");
        assert!(
            lines[1].starts_with("fetch → azure/dep (not usable:"),
            "{lines:?}"
        );
    }
}
