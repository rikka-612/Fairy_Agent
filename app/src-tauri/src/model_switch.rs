use super::*;
use chatgpt::ChatGptModel;
const CATALOG_TTL: Duration = Duration::from_secs(300);
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelState {
    mode: &'static str,
    models: Vec<ChatGptModel>,
    model: String,
    effort: String,
    efforts: Vec<String>,
}

#[derive(PartialEq, Eq, Clone)]
enum CatalogKey {
    Plan(String),
    Api(config::ProviderAccount),
}

pub struct Catalog {
    key: CatalogKey,
    fetched: Instant,
    models: Vec<ChatGptModel>,
}

fn slot(short: Option<bool>) -> &'static str {
    if short.unwrap_or(false) { "agent" } else { "deep" }
}

fn catalog_key(state: &App, cfg: &Config, slot: &str) -> CatalogKey {
    if state.chatgpt.ready() {
        CatalogKey::Plan(state.chatgpt.status().email)
    } else {
        CatalogKey::Api(cfg.route_for_slot(slot))
    }
}

async fn api_models(route: &config::ProviderAccount) -> Option<Vec<ChatGptModel>> {
    let base = route.base_url.trim().trim_end_matches('/');
    let api_key = route.api_key.trim();
    if api_key.is_empty() || base.is_empty() {
        return None;
    }
    let mut client = reqwest::Client::builder().timeout(Duration::from_secs(6)).user_agent(llm::USER_AGENT);
    if !route.use_proxy {
        client = client.no_proxy();
    }
    let response = client.build().ok()?
        .get(format!("{base}/models"))
        .bearer_auth(api_key)
        .send().await.ok()?
        .error_for_status().ok()?;
    Some(chatgpt::parse_models_response(&response.json().await.ok()?))
}

async fn discover(state: &App, cfg: &Config, key: &CatalogKey) {
    let _fetch = state.model_catalog_fetch.lock().await;
    if state.model_catalogs.lock().unwrap().iter().any(|entry| {
        &entry.key == key && entry.fetched.elapsed() < CATALOG_TTL
    }) {
        return;
    }
    let models = match key {
        CatalogKey::Api(route) => api_models(route).await,
        CatalogKey::Plan(_) => tokio::time::timeout(Duration::from_secs(8), state.chatgpt.list_models(cfg))
            .await.ok().and_then(Result::ok),
    };
    if let Some(models) = models.filter(|models| !models.is_empty()) {
        let mut cache = state.model_catalogs.lock().unwrap();
        cache.retain(|entry| &entry.key != key);
        cache.push(Catalog { key: key.clone(), fetched: Instant::now(), models });
    }
}

fn efforts(key: &CatalogKey, models: &[ChatGptModel], model: &str, slot: &str) -> Vec<String> {
    let mut choices = match key {
        CatalogKey::Plan(_) => models.iter().find(|entry| entry.slug == model)
            .map(|entry| entry.efforts.clone()).unwrap_or_default(),
        CatalogKey::Api(route) => onboard::supported_efforts(&route.provider, model),
    };
    if choices.is_empty() {
        choices = ["low", "medium", "high", "xhigh", "max"].map(str::to_string).into();
    }
    if slot == "agent" && matches!(key, CatalogKey::Plan(_)) {
        choices.insert(0, String::new());
    }
    choices
}

fn current_state(state: &App, cfg: &Config, slot: &str) -> ModelState {
    let key = catalog_key(state, cfg, slot);
    let (mut models, fresh) = state.model_catalogs.lock().unwrap().iter()
        .find(|entry| entry.key == key)
        .map(|entry| (entry.models.clone(), entry.fetched.elapsed() < CATALOG_TTL))
        .unwrap_or_default();
    let mut add = |slug: &str| {
        if !slug.is_empty() && !models.iter().any(|item| item.slug == slug) {
            models.push(ChatGptModel { slug: slug.into(), display_name: slug.into(), efforts: Vec::new() });
        }
    };
    let (mode, model, effort) = match &key {
        CatalogKey::Plan(_) => {
            let deep = state.chatgpt.active_deep_model(cfg);
            let codex = state.chatgpt.active_codex_model(cfg).unwrap_or_else(|| deep.clone());
            add(&deep);
            add(&codex);
            if !fresh {
                for fallback in [
                    state.chatgpt.active_fast_model(cfg).as_str(),
                    chatgpt::DEFAULT_DEEP_MODEL,
                    chatgpt::DEFAULT_FAST_MODEL,
                    chatgpt::DEFAULT_CODEX_MODEL,
                    "gpt-6.2-astra",
                ] {
                    add(fallback);
                }
            }
            if slot == "agent" {
                ("chatgpt", codex, state.chatgpt.active_codex_effort(cfg).unwrap_or_default())
            } else {
                ("chatgpt", deep, state.chatgpt.active_deep_effort(cfg))
            }
        }
        CatalogKey::Api(route) => {
            for (name, configured) in [("fast", cfg.model.as_str()), ("deep", cfg.deep_model()), ("agent", &cfg.agent_model)] {
                if cfg.route_for_slot(name) == *route {
                    add(configured);
                }
            }
            for default in onboard::provider_model_defaults(route) {
                add(default);
            }
            if slot == "agent" {
                ("apikey", cfg.agent_model.clone(), cfg.agent_effort.clone())
            } else {
                ("apikey", cfg.deep_model().to_string(), cfg.main_effort.clone())
            }
        }
    };
    let efforts = efforts(&key, &models, &model, slot);
    ModelState { mode, models, model, effort, efforts }
}

#[tauri::command]
pub async fn model_state(state: State<'_, App>, short: Option<bool>, fetch: Option<bool>) -> Result<ModelState, String> {
    let slot = slot(short);
    if fetch.unwrap_or(true) {
        let cfg = state.turn_cfg.lock().unwrap().clone();
        discover(&state, &cfg, &catalog_key(&state, &cfg, slot)).await;
    }
    let cfg = state.turn_cfg.lock().unwrap();
    Ok(current_state(&state, &cfg, slot))
}

pub(crate) async fn model_state_for_app(app: &AppHandle, short: Option<bool>, fetch: Option<bool>) -> Result<ModelState, String> {
    let state = app.state::<App>();
    let slot = slot(short);
    if fetch.unwrap_or(true) {
        let cfg = state.turn_cfg.lock().unwrap().clone();
        discover(&state, &cfg, &catalog_key(&state, &cfg, slot)).await;
    }
    let cfg = state.turn_cfg.lock().unwrap();
    Ok(current_state(&state, &cfg, slot))
}

#[tauri::command]
pub fn set_model(app: AppHandle, model: String, effort: Option<String>, short: Option<bool>) -> Result<ModelState, String> {
    let model = model.trim();
    if model.is_empty() || model.len() > 512 || model.chars().any(char::is_whitespace) {
        return Err("Invalid model name".into());
    }
    let state = app.state::<App>();
    let slot = slot(short);
    let dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    let _update = onboard::CONFIG_UPDATE.lock().unwrap();
    let mut runtime = state.turn_cfg.lock().unwrap();
    let current = current_state(&state, &runtime, slot);
    let key = catalog_key(&state, &runtime, slot);
    let valid = efforts(&key, &current.models, model, slot);
    let effort = match effort {
        Some(effort) if valid.contains(&effort) => effort,
        Some(_) => return Err("This model does not support that thinking effort".into()),
        None if valid.contains(&current.effort) => current.effort,
        None => onboard::default_effort_for_slot(slot, &valid),
    };
    // Save only persisted settings. Config::load also resolves environment credentials.
    let source = std::fs::read(Config::path(&dir)).map_err(|e| e.to_string())?;
    let mut saved: Config = serde_json::from_slice(&source).map_err(|e| e.to_string())?;
    match key {
        CatalogKey::Plan(_) => {
            let deep_effort = if effort.is_empty() {
                onboard::default_effort_for_slot("deep", &efforts(&key, &current.models, model, "deep"))
            } else {
                effort.clone()
            };
            saved.chatgpt_model = model.into();
            saved.chatgpt_codex_model = model.into();
            saved.chatgpt_codex_effort = effort.clone();
            saved.main_effort = deep_effort.clone();
            saved.save(&dir).map_err(|e| e.to_string())?;
            state.chatgpt.set_model_overrides(Some(model.into()), None);
            state.chatgpt.set_effort_overrides(Some(deep_effort), None);
            state.chatgpt.set_codex_override(model);
            state.chatgpt.set_codex_effort_override(&effort);
            runtime.chatgpt_model = saved.chatgpt_model;
            runtime.chatgpt_codex_model = saved.chatgpt_codex_model;
            runtime.chatgpt_codex_effort = saved.chatgpt_codex_effort;
            // The API fallback uses its own effort when the plan is unavailable.
        }
        CatalogKey::Api(route) => {
            let update_deep = slot == "deep" || runtime.route_for_slot("deep") == route;
            let update_agent = slot == "agent" || runtime.route_for_slot("agent") == route;
            if update_deep {
                saved.deep_model = model.into();
                saved.main_effort = effort.clone();
                saved.deep_effort = effort.clone();
            }
            if update_agent {
                saved.agent_model = model.into();
                saved.agent_effort = effort.clone();
            }
            saved.save(&dir).map_err(|e| e.to_string())?;
            if update_deep {
                runtime.deep_model = saved.deep_model;
                runtime.main_effort = saved.main_effort;
                runtime.deep_effort = saved.deep_effort;
            }
            if update_agent {
                runtime.agent_model = saved.agent_model;
                runtime.agent_effort = saved.agent_effort;
            }
        }
    }
    let result = current_state(&state, &runtime, slot);
    crate::log!("set_model: {} {slot} model={:?} effort={:?}", result.mode, result.model, result.effort);
    let _ = app.emit("model:changed", ());
    Ok(result)
}
