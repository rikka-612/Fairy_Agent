//! Only the main panel can update speech credentials. Recording tasks retain
//! their own snapshot; only non-secret metadata is sent to the webviews.
use super::doubao::{self, Key};
use keyring::{Entry, Error};
use serde::{Deserialize, Serialize};
use std::{path::Path, sync::Arc};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

const KEYCHAIN_ERROR: &str = "无法访问系统凭据，请检查本机钥匙串或凭据管理器。";
const OVERRIDE: &str = "语音密钥由环境变量或开发配置指定，请先取消该配置并重启 Fairy。";

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Source {
    #[default]
    Unset,
    Environment,
    Development,
    Stored,
    File,
}

#[derive(Default)]
pub(super) struct Settings {
    source: Source,
    pub(super) key: Option<Result<Key, String>>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct KeyInfo {
    source: Source,
    configured: bool,
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "camelCase")]
pub(crate) enum Change {
    Test,
    Save { key: String },
    Remove,
}

fn entry() -> Result<Entry, String> {
    Entry::new("com.rikka.agent.voice", "doubao-realtime").map_err(|_| KEYCHAIN_ERROR.into())
}

impl Settings {
    fn new(source: Source, key: Result<Key, String>) -> Self {
        Self {
            source,
            key: Some(key),
        }
    }

    pub(super) fn load(dir: &Path) -> Self {
        if let Ok(value) = std::env::var("FAIRY_DOUBAO_API_KEY")
            && !value.trim().is_empty()
        {
            return Self::new(Source::Environment, Key::parse(value));
        }
        #[cfg(debug_assertions)]
        if let Some(key) = Key::file(Path::new(env!("CARGO_MANIFEST_DIR"))) {
            return Self::new(Source::Development, key);
        }
        match entry() {
            Ok(store) => Self::local(&store, dir),
            Err(e) => Self::new(Source::Stored, Err(e)),
        }
    }

    fn local(store: &Entry, dir: &Path) -> Self {
        match store.get_password() {
            Ok(value) => Self::new(Source::Stored, Key::parse(value)),
            Err(Error::NoEntry) => Self::legacy(dir),
            Err(_) => Self::new(Source::Stored, Err(KEYCHAIN_ERROR.into())),
        }
    }

    fn legacy(dir: &Path) -> Self {
        Key::file(dir)
            .map(|key| Self::new(Source::File, key))
            .unwrap_or_default()
    }

    fn info(&self) -> KeyInfo {
        KeyInfo {
            source: self.source,
            configured: matches!(self.key, Some(Ok(_))),
            error: self.key.as_ref().and_then(|k| k.as_ref().err()).cloned(),
        }
    }

    fn editable(&self) -> Result<(), String> {
        match self.source {
            Source::Environment | Source::Development => Err(OVERRIDE.into()),
            _ => Ok(()),
        }
    }

    // Verify first. A bad key, a timeout or a storage failure leaves the
    // previous credential and the running voice provider untouched.
    async fn replace(
        value: String,
        store: Arc<Entry>,
        verify: impl AsyncFnOnce(Key) -> Result<(), String>,
    ) -> Result<Self, String> {
        let key = Key::parse(value)?;
        verify(key.clone()).await?;
        tauri::async_runtime::spawn_blocking(move || {
            store
                .set_password(key.secret())
                .map_err(|_| KEYCHAIN_ERROR.to_string())?;
            Ok(Self::new(Source::Stored, Ok(key)))
        })
        .await
        .map_err(|_| KEYCHAIN_ERROR)?
    }

    fn remove(store: Entry, dir: &Path) -> Result<Self, String> {
        match store.delete_credential() {
            Ok(()) | Err(Error::NoEntry) => Ok(Self::legacy(dir)),
            Err(_) => Err(KEYCHAIN_ERROR.into()),
        }
    }
}

fn main_only(window: &WebviewWindow) -> Result<(), String> {
    if window.label() == "main" {
        Ok(())
    } else {
        Err("请在 Fairy 主对话中配置语音。".into())
    }
}

#[tauri::command]
pub(crate) fn voice_key_status(app: AppHandle, window: WebviewWindow) -> Result<KeyInfo, String> {
    main_only(&window)?;
    Ok(app.state::<crate::App>().voice.cloud.lock().unwrap().info())
}

#[tauri::command]
pub(crate) async fn voice_key_update(
    app: AppHandle,
    window: WebviewWindow,
    change: Change,
) -> Result<KeyInfo, String> {
    main_only(&window)?;
    let st = app.state::<crate::App>();
    let voice = &st.voice;
    let _guard = voice
        .changing
        .try_lock()
        .map_err(|_| "正在处理语音设置，请稍候。")?;
    let current = voice.cloud.lock().unwrap().info();
    if matches!(change, Change::Test) {
        let key = voice.key()?.ok_or("尚未配置豆包语音。")?;
        doubao::verify(key).await?;
        return Ok(current);
    }
    voice.cloud.lock().unwrap().editable()?;
    let next = match change {
        Change::Save { key } => Settings::replace(key, Arc::new(entry()?), doubao::verify).await?,
        Change::Remove if current.source == Source::Stored => {
            let dir = app
                .path()
                .app_config_dir()
                .map_err(|_| "无法打开 Fairy 配置目录。")?;
            tauri::async_runtime::spawn_blocking(move || Settings::remove(entry()?, &dir))
                .await
                .map_err(|_| KEYCHAIN_ERROR)??
        }
        _ => return Err("只能移除在 Fairy 中保存的语音密钥。".into()),
    };
    let info = next.info();
    *voice.cloud.lock().unwrap() = next;
    let _ = app.emit("voice:settings", ());
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_store() -> Entry {
        Entry::new_with_credential(Box::new(keyring::mock::MockCredential::default()))
    }

    #[tokio::test]
    async fn rejects_bad_keys_before_writing_and_never_returns_the_secret() {
        let store = Arc::new(fake_store());
        store.set_password("original-secret").unwrap();
        let err = Settings::replace("new-secret".into(), store.clone(), async |_| {
            Err("rejected".into())
        })
        .await;
        assert_eq!(err.err().as_deref(), Some("rejected"));
        assert_eq!(store.get_password().unwrap(), "original-secret");
        let bad = Settings::replace("bad key".into(), store.clone(), async |_| {
            panic!("invalid key reached network")
        })
        .await;
        assert!(bad.is_err());
        let updated = Settings::replace("  new-secret ".into(), store.clone(), async |key| {
            assert_eq!(key.secret(), "new-secret");
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(store.get_password().unwrap(), "new-secret");
        let info = serde_json::to_value(updated.info()).unwrap();
        assert_eq!(
            info,
            serde_json::json!({"source":"stored","configured":true,"error":null})
        );
    }

    #[test]
    fn keychain_precedes_legacy_files_and_only_the_saved_key_is_removed() {
        let store = fake_store();
        let dir = std::env::temp_dir().join(format!("fairy-voice-test-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        assert!(!Settings::local(&store, &dir).info().configured);
        let old = dir.join("doubao-voice.local.key");
        std::fs::write(&old, "manual-token").unwrap();
        assert!(Settings::local(&store, &dir).info().source == Source::File);
        store.set_password("ui-token").unwrap();
        let voice = super::super::Voice::new(dir.clone(), None);
        *voice.cloud.lock().unwrap() = Settings::local(&store, &dir);
        assert_eq!(voice.status().provider, "doubao");
        let session_key = voice.key().unwrap().unwrap();
        *voice.cloud.lock().unwrap() = Settings::remove(store, &dir).unwrap();
        assert_eq!(voice.key().unwrap().unwrap().secret(), "manual-token");
        assert_eq!(session_key.secret(), "ui-token");
        std::fs::remove_file(old).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn explicit_overrides_are_visible_but_not_editable() {
        for source in [Source::Environment, Source::Development] {
            let settings = Settings::new(source, Key::parse("test-only".into()));
            assert!(settings.info().configured && settings.editable().is_err());
        }
    }

    #[tokio::test]
    #[ignore = "opens a real Doubao session using the local file without sending audio"]
    async fn real_validation_without_audio() {
        let dir = std::path::PathBuf::from(std::env::var_os("FAIRY_ASR_TEST_CONFIG").unwrap());
        let key = Key::file(&dir)
            .expect("missing test configuration")
            .unwrap();
        doubao::verify(key).await.unwrap();
    }
}
