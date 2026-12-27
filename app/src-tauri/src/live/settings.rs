//! Only the main settings page receives credential status. A Live session keeps
//! its own video provider and key together until the session closes.
use crate::{
    App,
    config::{Config, ProviderAccount},
    db::DocStore,
};
use keyring::{Entry, Error};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, WebviewWindow};

pub(crate) const GEMINI: &str = "gemini-live-1";
pub(crate) const QWEN: &str = "qwen3.8-omni-flash-realtime";
const SYSTEM_ONE: &str = "systemone";
const STORE_ERROR: &str = "无法访问系统凭据，请检查本机钥匙串或凭据管理器。";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Video {
    Gemini,
    Qwen,
}

impl Video {
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Gemini => GEMINI,
            Self::Qwen => QWEN,
        }
    }

    pub(crate) fn key(self) -> Result<Option<VideoKey>, String> {
        let (secret, _) = video_secret(self, &entry(self.id())?)?;
        Ok(secret.map(|secret| VideoKey {
            model: self,
            secret,
        }))
    }
}

#[derive(Clone)]
pub(crate) struct VideoKey {
    pub model: Video,
    pub secret: String,
}

pub(crate) fn session_key(app: &AppHandle) -> Result<Option<VideoKey>, String> {
    app.state::<super::Service>()
        .0
        .lock()
        .unwrap()
        .video
        .clone()
        .transpose()
}

pub(crate) fn selected(doc: &DocStore) -> Video {
    doc.load(None).unwrap_or_else(|| {
        if std::env::var("FAIRY_OMNI_MODEL").as_deref() == Ok(GEMINI) {
            Video::Gemini
        } else {
            Video::Qwen
        }
    })
}

fn entry(account: &str) -> Result<Entry, String> {
    Entry::new("com.rikka.agent.voice", account).map_err(|_| STORE_ERROR.into())
}

fn stored(store: &Entry) -> Result<Option<String>, String> {
    match store.get_password() {
        Ok(key) => Ok(Some(key)),
        Err(Error::NoEntry) => Ok(None),
        Err(_) => Err(STORE_ERROR.into()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Source {
    Unset,
    Stored,
    Environment,
    File,
}

fn video_secret(model: Video, store: &Entry) -> Result<(Option<String>, Source), String> {
    if let Some(key) = stored(store)? {
        return Ok((Some(key), Source::Stored));
    }
    if model == Video::Qwen
        && let Some(key) = std::env::var("FAIRY_OMNI_API_KEY")
            .ok()
            .filter(|k| !k.trim().is_empty())
    {
        return Ok((Some(key), Source::Environment));
    }
    Ok((None, Source::Unset))
}

fn decision_route(key: String) -> ProviderAccount {
    ProviderAccount {
        api_key: key,
        provider: SYSTEM_ONE.into(),
        base_url: "https://ark.cn-beijing.volces.com/api/v1".into(),
        ..Default::default()
    }
}

pub(crate) fn load_decision(cfg: &mut Config) -> Result<(), String> {
    cfg.live_decision = stored(&entry(SYSTEM_ONE)?)?.map(decision_route);
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Status {
    active: Video,
    gemini: Source,
    qwen: Source,
    system_one: Source,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "camelCase")]
pub(crate) enum Change {
    Select { model: Video },
    SaveVideo { model: Video, key: String },
    RemoveVideo { model: Video },
    SaveDecision { key: String },
    RemoveDecision,
}

fn store_key(store: &Entry, key: &str) -> Result<(), String> {
    let key = key.trim();
    if key.is_empty() || key.chars().any(char::is_whitespace) {
        return Err("请填写完整的 API Key。".into());
    }
    store.set_password(key).map_err(|_| STORE_ERROR.into())
}

fn remove_key(store: &Entry) -> Result<(), String> {
    store.delete_credential().map_err(|_| STORE_ERROR.into())
}

/// No keys are returned to the webview or passed through chat.
#[tauri::command(async)]
pub(crate) fn live_settings(
    app: AppHandle,
    window: WebviewWindow,
    change: Option<Change>,
) -> Result<Status, String> {
    if window.label() != "main" {
        return Err("请在 Fairy 设置中管理 Live 模型。".into());
    }
    let st = app.state::<App>();
    let doc = DocStore::new(st.db.clone(), "live_video_model");
    match change {
        Some(Change::Select { model }) => {
            model.key()?.ok_or("请先填写视频流模型的 API Key。")?;
            doc.try_save(&model)?;
        }
        Some(Change::SaveVideo { model, key }) => {
            store_key(&entry(model.id())?, &key)?;
            doc.try_save(&model)?;
        }
        Some(Change::RemoveVideo { model }) => remove_key(&entry(model.id())?)?,
        Some(Change::SaveDecision { key }) => {
            store_key(&entry(SYSTEM_ONE)?, &key)?;
            st.turn_cfg.lock().unwrap().live_decision = Some(decision_route(key.trim().into()));
        }
        Some(Change::RemoveDecision) => {
            remove_key(&entry(SYSTEM_ONE)?)?;
            st.turn_cfg.lock().unwrap().live_decision = None;
        }
        None => {}
    }
    let system_one = {
        let cfg = st.turn_cfg.lock().unwrap();
        if cfg.live_decision.is_some() {
            Source::Stored
        } else if cfg.system_one().is_some() {
            Source::File
        } else {
            Source::Unset
        }
    };
    Ok(Status {
        active: selected(&doc),
        gemini: video_secret(Video::Gemini, &entry(GEMINI)?)?.1,
        qwen: video_secret(Video::Qwen, &entry(QWEN)?)?.1,
        system_one,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_credentials_stay_separate_and_out_of_settings_json() {
        let store =
            || Entry::new_with_credential(Box::new(keyring::mock::MockCredential::default()));
        let (gemini, qwen, decision) = (store(), store(), store());
        for (entry, key) in [
            (&gemini, "gemini-test"),
            (&qwen, "qwen-test"),
            (&decision, "decision-test"),
        ] {
            store_key(entry, key).unwrap();
        }
        assert_eq!(
            video_secret(Video::Gemini, &gemini).unwrap().0.as_deref(),
            Some("gemini-test")
        );
        assert_eq!(
            video_secret(Video::Qwen, &qwen).unwrap().0.as_deref(),
            Some("qwen-test")
        );
        let mut cfg = Config::default();
        cfg.live_decision = stored(&decision).unwrap().map(decision_route);
        assert_eq!(cfg.system_one().unwrap().api_key, "decision-test");
        assert!(
            !serde_json::to_string(&cfg)
                .unwrap()
                .contains("decision-test")
        );
        assert!(store_key(&gemini, "  ").is_err());
        remove_key(&gemini).unwrap();
        assert_eq!(
            video_secret(Video::Gemini, &gemini).unwrap(),
            (None, Source::Unset)
        );
        assert_eq!(stored(&qwen).unwrap().as_deref(), Some("qwen-test"));
        assert!(
            serde_json::from_str::<Change>(r#"{"action":"select","model":"systemOne"}"#).is_err()
        );
    }

    #[test]
    fn video_choice_survives_reopening_and_decision_keeps_legacy_route() {
        let db =
            std::sync::Arc::new(crate::db::Db::open(std::path::Path::new(":memory:")).unwrap());
        let open = || DocStore::new(db.clone(), "live_video_model");
        for model in [Video::Gemini, Video::Qwen] {
            open().try_save(&model).unwrap();
            assert_eq!(selected(&open()), model);
        }
        let mut cfg = Config::default();
        cfg.providers
            .insert(SYSTEM_ONE.into(), decision_route("legacy".into()));
        assert_eq!(cfg.system_one().unwrap().api_key, "legacy");
        cfg.live_decision = Some(decision_route("saved".into()));
        assert_eq!(cfg.system_one().unwrap().api_key, "saved");
        cfg.live_decision = None;
        assert_eq!(cfg.system_one().unwrap().api_key, "legacy");
    }
}
