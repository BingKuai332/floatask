use crate::{
    assets,
    data::{self, Config},
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::LazyLock,
};

impl Config {
    pub fn onboarded(&self) -> bool {
        self.extra.get("onboarded").and_then(Value::as_bool) == Some(true)
    }

    pub fn bubble_position(&self) -> Option<(i32, i32)> {
        let position = self.extra.get("bubblePosition")?;
        Some((
            position["x"].as_i64()?.try_into().ok()?,
            position["y"].as_i64()?.try_into().ok()?,
        ))
    }
}

pub fn read(dir: &Path) -> Result<Config> {
    let path = dir.join("config.json");
    let mut config: Config = data::load(&path)?;
    for key in ["initial", "followup", "vision"] {
        if !config.model_profiles.contains_key(key) {
            config.model_profiles.insert(key.into(), Default::default());
        }
    }
    Ok(config)
}
pub fn public(config: &Config, meta: &Value, hotkey: bool, actual_hotkey: &str) -> Value {
    static PRESETS: LazyLock<Value> =
        LazyLock::new(|| serde_json::from_str(include_str!("presets.json")).unwrap());
    let mut result = serde_json::to_value(config).unwrap();
    let object = result.as_object_mut().unwrap();
    object.remove("apiKeyEnc");
    object.remove("apiKey");
    object.insert(
        "hasApiKey".into(),
        json!(!config.model.api_key_enc.is_empty()),
    );
    for (key, profile) in &config.model_profiles {
        if let Some(p) = object["modelProfiles"][key].as_object_mut() {
            p.remove("apiKeyEnc");
            p.insert(
                "hasApiKey".into(),
                json!(!profile.model.api_key_enc.is_empty()),
            );
        }
    }
    object.insert("presets".into(), PRESETS.clone());
    object.insert("hotkeyOk".into(), json!(hotkey));
    object.insert("firstRun".into(), json!(!config.onboarded()));
    object.insert("appVersion".into(), json!(env!("CARGO_PKG_VERSION")));
    object.insert("isPackaged".into(), json!(true));
    if let Some(meta) = meta.as_object() {
        object.extend(meta.clone());
    }
    object.insert("actualHotkey".into(), json!(actual_hotkey));
    result
}
pub fn font(config: &Config, dir: &Path) -> Value {
    let custom = assets::custom_font(dir, &config.custom_font_file).is_some();
    let extra = |key| config.extra.get(key).unwrap_or(&Value::Null);
    json!({"family":if config.font_family=="custom"&&!custom {"system"}else{&config.font_family},
        "size":config.font_size,"lineHeight":extra("lineHeight").as_f64().unwrap_or(1.72),
        "scope":extra("fontScope").as_str().unwrap_or("all"),"customFile":if custom {&config.custom_font_file} else {""},
        "customName":if custom {extra("customFontName").as_str().unwrap_or("")} else {""}})
}
pub fn patch(config: &Config, patch: &Value, onboard: bool) -> Result<Config> {
    let mut v = serde_json::to_value(config)?;
    let object = v.as_object_mut().context("invalid settings")?;
    let p = patch.as_object().context("invalid settings patch")?;
    for name in [
        "provider",
        "baseUrl",
        "model",
        "temperature",
        "maxTokens",
        "vision",
        "searchProvider",
        "searxngUrl",
        "webEnabled",
        "hotkey",
        "showBubble",
        "saveHistory",
        "historyRetentionDays",
        "theme",
        "language",
        "fontFamily",
        "fontSize",
        "lineHeight",
        "fontScope",
        "autoLaunch",
        "ocrLanguage",
        "ocrTreatment",
        "ocrUpscale",
        "onboardingStep",
        "autoCheckUpdates",
        "resultExpanded",
        "bubblePosition",
    ] {
        if let Some(value) = p.get(name) {
            object.insert(name.into(), value.clone());
        }
    }
    if onboard && p.get("keepOnboarding").and_then(Value::as_bool) != Some(true) {
        object.insert("onboarded".into(), json!(true));
    }
    if (object.get("baseUrl").and_then(Value::as_str) != Some(config.model.url.as_str())
        || object.get("provider").and_then(Value::as_str) != Some(config.model.provider.as_str()))
        && !config.model.api_key_enc.is_empty()
        && !patch["apiKey"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
    {
        if onboard {
            object.insert("apiKeyEnc".into(), json!(""));
        } else {
            bail!("端点或协议已更改，请重新填写 API Key");
        }
    }
    apply_key(object, patch)?;
    if let Some(profiles) = patch["modelProfiles"].as_object() {
        for key in ["initial", "followup", "vision"] {
            if let Some(profile) = profiles.get(key).and_then(Value::as_object) {
                let target = v["modelProfiles"][key]
                    .as_object_mut()
                    .context("missing profile")?;
                for name in [
                    "enabled",
                    "customService",
                    "provider",
                    "baseUrl",
                    "model",
                    "temperature",
                    "maxTokens",
                    "vision",
                ] {
                    if let Some(value) = profile.get(name) {
                        target.insert(name.into(), value.clone());
                    }
                }
                let local_patch = &patch["modelProfiles"][key];
                if let Some(old) = config.model_profiles.get(key)
                    && (target.get("baseUrl").and_then(Value::as_str)
                        != Some(old.model.url.as_str())
                        || target.get("provider").and_then(Value::as_str)
                            != Some(old.model.provider.as_str()))
                    && !local_patch["apiKey"]
                        .as_str()
                        .is_some_and(|s| !s.trim().is_empty())
                {
                    target.insert("apiKeyEnc".into(), json!(""));
                }
                apply_key(target, local_patch)?;
            }
        }
    }
    let mut result: Config = serde_json::from_value(v)?;
    if crate::platform::parse_hotkey(&result.hotkey).is_none() {
        bail!("快捷键格式无效");
    }
    if !matches!(
        result.theme.as_str(),
        "system" | "light" | "dark" | "industrial"
    ) {
        result.theme = "system".into();
    }
    if !matches!(result.language.as_str(), "en" | "zh-CN") {
        result.language = "zh-CN".into();
    }
    if result.search_provider == "searxng" {
        crate::search::web_url(&result.searxng_url)?;
    }
    result.font_size = result.font_size.clamp(10.0, 26.0);
    result.model.temperature = result.model.temperature.clamp(0.0, 2.0);
    result.model.max_tokens = result.model.max_tokens.clamp(64, 32768);
    Ok(result)
}
fn apply_key(object: &mut serde_json::Map<String, Value>, patch: &Value) -> Result<()> {
    if patch["clearApiKey"].as_bool() == Some(true) {
        object.insert("apiKeyEnc".into(), json!(""));
    } else if let Some(key) = patch["apiKey"].as_str().filter(|k| !k.trim().is_empty()) {
        object.insert("apiKeyEnc".into(), json!(data::encrypt(key.trim())?));
    }
    Ok(())
}
pub fn import_font(dir: &Path) -> Result<Option<(String, String)>> {
    let Some(path) = rfd::FileDialog::new()
        .add_filter("Fonts", &["ttf", "otf", "ttc", "woff", "woff2"])
        .pick_file()
    else {
        return Ok(None);
    };
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(ext.as_str(), "ttf" | "otf" | "ttc" | "woff" | "woff2")
        || path.metadata()?.len() > 35 * 1024 * 1024
    {
        bail!("不支持的字体文件或文件过大");
    }
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Custom font")
        .to_owned();
    let dest = format!("custom-{}-{ext}.{ext}", data::now());
    std::fs::create_dir_all(dir.join("fonts"))?;
    std::fs::copy(path, dir.join("fonts").join(&dest))?;
    Ok(Some((dest, name)))
}
pub fn with_font(
    config: &Config,
    input: &Value,
    imported: Option<(String, String)>,
) -> Result<Config> {
    let mut v = serde_json::to_value(config)?;
    for (source, target) in [
        ("family", "fontFamily"),
        ("size", "fontSize"),
        ("lineHeight", "lineHeight"),
        ("scope", "fontScope"),
    ] {
        if let Some(value) = input.get(source) {
            v[target] = value.clone();
        }
    }
    if let Some((file, name)) = imported {
        v["customFontFile"] = json!(file);
        v["customFontName"] = json!(name);
        v["fontFamily"] = json!("custom");
    }
    Ok(serde_json::from_value(v)?)
}
pub fn dir() -> PathBuf {
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--data-dir" {
            if let Some(next) = args.next() {
                return next.into();
            }
        }
    }
    if std::env::var_os("FLOATASK_USER_DATA").is_some() {
        return data::directory();
    }
    std::env::current_exe()
        .ok()
        .and_then(|x| x.parent().map(|p| p.join("userdata")))
        .unwrap_or_else(data::directory)
}
pub fn records(dir: &Path) -> Result<data::History> {
    data::load(&dir.join("history.json"))
}
pub fn record_summary(record: &data::Record) -> Value {
    let snippet = crate::search::shorten(
        record
            .messages
            .iter()
            .rev()
            .find(|m| m.role == "assistant")
            .map_or(&record.selection_text, |m| &m.content),
        160,
    );
    json!({
        "id": record.id, "title": record.title, "snippet": snippet,
        "favorite": record.favorite, "updatedAt": record.updated_at,
        "messageCount": record.messages.len(), "sourceCount": record.sources.len(),
        "hasImage": record.extra.get("hasImage"), "source": record.extra.get("source")
    })
}
pub fn publish_record(dir: &Path, config: &Config, record: &data::Record) -> Result<()> {
    let mut history = records(dir)?;
    let mut record = record.clone();
    if let Some(old) = history.records.iter().find(|r| r.id == record.id) {
        record.favorite = old.favorite;
    }
    record.updated_at = data::now();
    record.selection_text = record.selection_text.chars().take(6000).collect();
    let mut remaining = 60_000;
    record.messages = record
        .messages
        .into_iter()
        .rev()
        .filter(|m| !m.content.is_empty())
        .filter_map(|mut m| {
            if remaining == 0 {
                return None;
            }
            m.content = m.content.chars().take(remaining).collect();
            remaining -= m.content.chars().count();
            Some(m)
        })
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    history.records.retain(|r| r.id != record.id);
    history.records.push(record);
    history.maintain(config.history_retention_days);
    data::save(&dir.join("history.json"), &history)
}
pub fn make_record(text: String, context: String, source: &str, has_image: bool) -> data::Record {
    let id = data::now();
    data::Record {
        id: format!("wv-{id}-{}", std::process::id()),
        created_at: id,
        updated_at: id,
        title: crate::search::shorten(&text, 48),
        selection_text: text,
        window_title: context,
        extra: BTreeMap::from([
            ("source".into(), json!(source)),
            ("hasImage".into(), json!(has_image)),
        ]),
        ..Default::default()
    }
}
