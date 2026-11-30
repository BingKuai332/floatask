use crate::{ocr::Treatment, search::Hit};
use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    ptr,
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Model {
    pub provider: String,
    #[serde(rename = "baseUrl")]
    pub url: String,
    #[serde(rename = "model")]
    pub name: String,
    pub api_key_enc: String,
    pub temperature: f32,
    pub max_tokens: u32,
    pub vision: bool,
}

impl Default for Model {
    fn default() -> Self {
        Self {
            provider: "deepseek".into(),
            url: "https://api.deepseek.com/v1".into(),
            name: "deepseek-chat".into(),
            api_key_enc: String::new(),
            temperature: 0.4,
            max_tokens: 1200,
            vision: false,
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Profile {
    pub enabled: bool,
    pub custom_service: bool,
    #[serde(with = "profile_model", flatten)]
    pub model: Model,
}

// Old profiles omit inherited service fields.
mod profile_model {
    use super::*;
    pub fn serialize<S: serde::Serializer>(
        model: &Model,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        model.serialize(serializer)
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Model, D::Error> {
        #[derive(Deserialize)]
        #[serde(default, rename_all = "camelCase")]
        struct Fields {
            provider: String,
            base_url: String,
            model: String,
            api_key_enc: String,
            temperature: f32,
            max_tokens: u32,
            vision: bool,
        }
        impl Default for Fields {
            fn default() -> Self {
                Self {
                    provider: String::new(),
                    base_url: String::new(),
                    model: String::new(),
                    api_key_enc: String::new(),
                    temperature: 0.4,
                    max_tokens: 1200,
                    vision: true,
                }
            }
        }
        let f = Fields::deserialize(deserializer)?;
        Ok(Model {
            provider: f.provider,
            url: f.base_url,
            name: f.model,
            api_key_enc: f.api_key_enc,
            temperature: f.temperature,
            max_tokens: f.max_tokens,
            vision: f.vision,
        })
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Config {
    #[serde(flatten)]
    pub model: Model,
    pub model_profiles: BTreeMap<String, Profile>,
    pub search_provider: String,
    pub searxng_url: String,
    pub web_enabled: bool,
    pub hotkey: String,
    pub save_history: bool,
    pub history_retention_days: u32,
    pub language: String,
    pub theme: String,
    pub font_family: String,
    pub font_size: f32,
    pub custom_font_file: String,
    pub auto_launch: bool,
    pub show_bubble: bool,
    pub ocr_language: String,
    pub ocr_treatment: Treatment,
    pub ocr_upscale: bool,
    pub translation_target: String,
    #[serde(flatten)]
    pub(crate) extra: BTreeMap<String, Value>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            model: Model::default(),
            model_profiles: BTreeMap::new(),
            search_provider: "bing".into(),
            searxng_url: String::new(),
            web_enabled: true,
            hotkey: "Alt+Q".into(),
            save_history: true,
            history_retention_days: 90,
            language: "zh-CN".into(),
            theme: "system".into(),
            font_family: "system".into(),
            font_size: 15.0,
            custom_font_file: String::new(),
            auto_launch: false,
            show_bubble: true,
            ocr_language: String::new(),
            ocr_treatment: Treatment::Contrast,
            ocr_upscale: true,
            translation_target: "简体中文".into(),
            extra: BTreeMap::new(),
        }
    }
}

impl Config {
    pub fn model_for(&self, followup: bool, has_image: bool) -> Model {
        let task = if followup { "followup" } else { "initial" };
        let mut model = self.with_profile(self.model_profiles.get(task).filter(|p| p.enabled));
        let vision = has_image && self.model.vision && model.vision;
        if vision && let Some(profile) = self.model_profiles.get("vision").filter(|p| p.enabled) {
            model = self.with_profile(Some(profile));
        }
        model.vision = vision;
        model
    }

    pub fn model_for_profile_test(&self, task: &str) -> Result<Model> {
        anyhow::ensure!(
            matches!(task, "initial" | "followup" | "vision"),
            "无效的模型任务"
        );
        Ok(self.with_profile(self.model_profiles.get(task)))
    }

    fn with_profile(&self, profile: Option<&Profile>) -> Model {
        let mut model = self.model.clone();
        if let Some(profile) = profile {
            if profile.custom_service {
                model.provider.clone_from(&profile.model.provider);
                model.url.clone_from(&profile.model.url);
                model.api_key_enc.clone_from(&profile.model.api_key_enc);
            }
            if !profile.model.name.is_empty() {
                model.name.clone_from(&profile.model.name);
            }
            model.temperature = profile.model.temperature;
            model.max_tokens = profile.model.max_tokens;
            model.vision = profile.model.vision;
        }
        model
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Message {
    pub role: String,
    pub content: String,
}
impl Message {
    pub fn new(role: &str, content: String) -> Self {
        Self {
            role: role.into(),
            content,
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Record {
    pub id: String,
    pub title: String,
    pub selection_text: String,
    pub window_title: String,
    pub created_at: u64,
    pub updated_at: u64,
    pub favorite: bool,
    pub messages: Vec<Message>,
    pub sources: Vec<Hit>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Default, Serialize, Deserialize)]
pub struct History {
    pub records: Vec<Record>,
}

impl History {
    pub fn maintain(&mut self, days: u32) {
        if days > 0 {
            let cutoff = now().saturating_sub(u64::from(days) * 86_400_000);
            self.records
                .retain(|r| r.favorite || r.updated_at >= cutoff);
        }
        self.records
            .sort_by_key(|r| std::cmp::Reverse(r.updated_at));
        let mut excess = self.records.len().saturating_sub(500);
        self.records.reverse();
        self.records.retain(|r| {
            let remove = excess > 0 && !r.favorite;
            if remove {
                excess -= 1;
            }
            !remove
        });
        self.records.reverse();
    }
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn directory() -> PathBuf {
    if let Some(dir) = std::env::var_os("FLOATASK_USER_DATA").filter(|s| !s.is_empty()) {
        return dir.into();
    }
    let portable = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|p| p.join("userdata")));
    if let Some(dir) = portable.filter(|p| p.is_dir()) {
        return dir;
    }
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("FloatAsk")
}

pub fn load<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    match fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str(raw.trim_start_matches('\u{feff}'))
            .with_context(|| format!("无法读取 {}", path.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(error).with_context(|| format!("无法读取 {}", path.display())),
    }
}

pub fn save(path: &Path, value: &impl Serialize) -> Result<()> {
    let dir = path.parent().context("缺少数据目录")?;
    fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    {
        let mut writer = io::BufWriter::new(file.as_file_mut());
        serde_json::to_writer_pretty(&mut writer, value)?;
        writer.flush()?;
    }
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

fn dpapi(bytes: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(bytes.len())?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    let ok = unsafe {
        if encrypt {
            CryptProtectData(
                &input,
                ptr::null(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                ptr::null_mut(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
    };
    if ok == 0 {
        return Err(io::Error::last_os_error()).context("Windows DPAPI 操作失败");
    }
    if output.pbData.is_null() {
        return Ok(Vec::new());
    }
    let bytes = unsafe {
        let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        bytes
    };
    Ok(bytes)
}

pub fn encrypt(key: &str) -> Result<String> {
    Ok(format!(
        "safe:{}",
        STANDARD.encode(dpapi(key.as_bytes(), true)?)
    ))
}

pub fn decrypt(key: &str) -> Result<String> {
    match key.split_once(':') {
        Some(("safe", data)) => Ok(String::from_utf8(dpapi(&STANDARD.decode(data)?, false)?)?),
        Some(("plain", data)) => Ok(String::from_utf8(STANDARD.decode(data)?)?),
        _ if key.is_empty() => Ok(String::new()),
        _ => bail!("未知的 API Key 格式"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_test_uses_selected_vision_endpoint_without_enabling_vision() -> Result<()> {
        let config: Config = serde_json::from_value(serde_json::json!({
            "baseUrl": "http://localhost:11434/v1",
            "model": "base",
            "vision": false,
            "modelProfiles": {
                "initial": {"enabled": true, "model": "initial"},
                "vision": {
                    "enabled": false,
                    "customService": true,
                    "provider": "claude",
                    "baseUrl": "http://localhost:18001/v1",
                    "model": "images"
                }
            }
        }))?;
        let selected = config.model_for_profile_test("vision")?;
        assert_eq!(selected.provider, "claude");
        assert_eq!(selected.url, "http://localhost:18001/v1");
        assert_eq!(selected.name, "images");
        assert_eq!(config.model_for(false, true).name, "initial");
        assert!(config.model_for_profile_test("unknown").is_err());
        Ok(())
    }

    #[test]
    fn existing_settings_round_trip() {
        let mut c: Config = serde_json::from_value(serde_json::json!({
            "baseUrl": "http://localhost:11434/v1", "model": "test",
            "vision": true, "resultExpanded": true,
            "modelProfiles": {"followup":{"enabled":true,"model":"other"}}
        }))
        .unwrap();
        assert_eq!(c.model.url, "http://localhost:11434/v1");
        assert_eq!(c.model_for(true, true).name, "other");
        assert!(c.model_for(true, true).vision);
        assert_eq!(serde_json::to_value(&c).unwrap()["resultExpanded"], true);
        c.ocr_language = "zh-Hant".into();
        let saved: Config = serde_json::from_value(serde_json::to_value(c).unwrap()).unwrap();
        assert_eq!(saved.ocr_language, "zh-Hant");
        assert_eq!(decrypt(&encrypt("test-key").unwrap()).unwrap(), "test-key");
    }
}
