use crate::{
    data::{self, Message, Model},
    ocr, search,
};
use anyhow::{Context, Result, bail};
use base64::{engine::general_purpose::STANDARD, write::EncoderStringWriter};
use image::{RgbaImage, codecs::jpeg::JpegEncoder};
use reqwest::blocking::Client;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, BufWriter, Read},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    OpenAi,
    Claude,
    Gemini,
}

impl Format {
    fn of(model: &Model) -> Self {
        match model.provider.as_str() {
            "claude" => Self::Claude,
            "gemini-native" => Self::Gemini,
            _ => Self::OpenAi,
        }
    }
}

pub fn endpoint(model: &Model) -> Result<reqwest::Url> {
    request_url(model, true)
}

pub fn client() -> Result<Client> {
    static CLIENT: std::sync::OnceLock<Client> = std::sync::OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client.clone());
    }
    Ok(Client::builder()
        .connect_timeout(Duration::from_secs(6))
        .pool_idle_timeout(Duration::from_secs(30))
        .pool_max_idle_per_host(2)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map(|client| CLIENT.get_or_init(|| client).clone())?)
}

fn request_url(model: &Model, stream: bool) -> Result<reqwest::Url> {
    let mut url = search::web_url(&model.url)?;
    let base = url.path().trim_end_matches('/');
    let action = match Format::of(model) {
        Format::OpenAi => {
            if base.ends_with("/chat/completions") {
                None
            } else if base.is_empty() && url.host_str() == Some("api.openai.com") {
                Some("/v1/chat/completions".into())
            } else {
                Some(format!("{base}/chat/completions"))
            }
        }
        Format::Claude => {
            if base.ends_with("/messages") {
                None
            } else if base.is_empty() {
                Some("/v1/messages".into())
            } else {
                Some(format!("{base}/messages"))
            }
        }
        Format::Gemini => {
            let method = if stream {
                "streamGenerateContent"
            } else {
                "generateContent"
            };
            if let Some((prefix, _)) = base
                .rsplit_once(':')
                .filter(|(_, s)| matches!(*s, "generateContent" | "streamGenerateContent"))
            {
                Some(format!("{prefix}:{method}"))
            } else {
                let name = model
                    .name
                    .trim()
                    .strip_prefix("models/")
                    .unwrap_or(model.name.trim());
                if name.is_empty()
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
                {
                    bail!("Gemini 模型名无效");
                }
                let base = if base.is_empty() { "/v1beta" } else { base };
                let prefix = if base.ends_with("/models") {
                    format!("{base}/{name}")
                } else {
                    format!("{base}/models/{name}")
                };
                Some(format!("{prefix}:{method}"))
            }
        }
    };
    if let Some(path) = action {
        url.set_path(&path);
    }
    if Format::of(model) == Format::Gemini {
        let pairs: Vec<_> = url
            .query_pairs()
            .into_owned()
            .filter(|(k, _)| k != "alt")
            .collect();
        url.set_query(None);
        if !pairs.is_empty() {
            url.query_pairs_mut().extend_pairs(pairs);
        }
        if stream {
            url.query_pairs_mut().append_pair("alt", "sse");
        }
    }
    Ok(url)
}

fn request_body(
    model: &Model,
    messages: &[Message],
    images: &[impl AsRef<str>],
    stream: bool,
) -> Result<Value> {
    let format = Format::of(model);
    let system = messages
        .iter()
        .filter(|m| m.role == "system")
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    if format == Format::OpenAi {
        let mut items: Vec<_> = messages
            .iter()
            .map(|m| json!({"role":m.role,"content":m.content}))
            .collect();
        if !images.is_empty() {
            let last = items.last_mut().context("没有提问内容")?;
            let mut parts = vec![json!({"type":"text","text":last["content"]})];
            parts.extend(
                images
                    .iter()
                    .map(|image| json!({"type":"image_url","image_url":{"url":image.as_ref()}})),
            );
            last["content"] = json!(parts);
        }
        return Ok(
            json!({"model":model.name,"messages":items,"stream":stream,"temperature":model.temperature,"max_tokens":model.max_tokens}),
        );
    }
    let mut items = Vec::new();
    for m in messages
        .iter()
        .filter(|m| matches!(m.role.as_str(), "user" | "assistant"))
    {
        let part = if format == Format::Claude {
            json!({"type":"text","text":m.content})
        } else {
            json!({"text":m.content})
        };
        let entry = if format == Format::Claude {
            json!({"role":m.role,"content":[part]})
        } else {
            json!({"role":if m.role=="assistant"{"model"}else{"user"},"parts":[part]})
        };
        items.push(entry);
    }
    if !images.is_empty() {
        let last = items.last_mut().context("没有提问内容")?;
        let key = if format == Format::Claude {
            "content"
        } else {
            "parts"
        };
        let parts = last[key].as_array_mut().context("没有图片内容")?;
        for image in images {
            let (mime, data) = image
                .as_ref()
                .strip_prefix("data:")
                .and_then(|s| s.split_once(";base64,"))
                .context("无效的图像编码")?;
            parts.push(if format == Format::Claude {
                json!({"type":"image","source":{"type":"base64","media_type":mime,"data":data}})
            } else {
                json!({"inline_data":{"mime_type":mime,"data":data}})
            });
        }
    }
    if format == Format::Claude {
        let mut body = json!({"model":model.name,"messages":items,"stream":stream,"max_tokens":model.max_tokens});
        if !system.is_empty() {
            body["system"] = json!(system);
        }
        return Ok(body);
    }
    let mut body = json!({"contents":items,"generationConfig":{"temperature":model.temperature,"maxOutputTokens":model.max_tokens}});
    if !system.is_empty() {
        body["systemInstruction"] = json!({"parts":[{"text":system}]});
    }
    Ok(body)
}

fn texts(format: Format, value: &mut Value, stream: bool) -> impl Iterator<Item = String> {
    let (text, parts) = match format {
        Format::OpenAi => (
            value.pointer_mut(if stream {
                "/choices/0/delta/content"
            } else {
                "/choices/0/message/content"
            }),
            None,
        ),
        Format::Claude if stream => {
            let text = match value["type"].as_str() {
                Some("content_block_delta") => value.pointer_mut("/delta/text"),
                Some("content_block_start") => value.pointer_mut("/content_block/text"),
                _ => None,
            };
            (text, None)
        }
        Format::Claude => (None, value.get_mut("content")),
        Format::Gemini => (None, value.pointer_mut("/candidates/0/content/parts")),
    };
    let take_string = |value: &mut Value| match value.take() {
        Value::String(text) => Some(text),
        _ => None,
    };
    text.into_iter().filter_map(take_string).chain(
        parts
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
            .filter(move |part| format != Format::Gemini || part["thought"] != true)
            .filter_map(move |part| part.get_mut("text").and_then(take_string)),
    )
}

pub fn image_url(image: &RgbaImage) -> Result<String> {
    let small = ocr::fit(image, 1600, false);
    let image = small.as_ref().unwrap_or(image);
    let url =
        EncoderStringWriter::from_consumer(String::from("data:image/jpeg;base64,"), &STANDARD);
    let mut writer = BufWriter::new(url);
    JpegEncoder::new_with_quality(&mut writer, 82).encode_image(image)?;
    Ok(writer
        .into_inner()
        .map_err(|error| error.into_error())?
        .into_inner())
}

pub fn ask(
    client: &Client,
    model: &Model,
    conversation: &[Message],
    images: &[RgbaImage],
    cancelled: &AtomicBool,
    receive: impl FnMut(String),
) -> Result<()> {
    let mut encoded = Vec::new();
    if model.vision {
        for image in images {
            if cancelled.load(Ordering::Relaxed) {
                return Ok(());
            }
            encoded.push(image_url(image)?);
        }
    }
    generate(
        client,
        model,
        conversation,
        &encoded,
        true,
        cancelled,
        receive,
    )
}

pub fn ask_encoded(
    client: &Client,
    model: &Model,
    conversation: &[Message],
    image: Option<&str>,
    cancelled: &AtomicBool,
    receive: impl FnMut(String),
) -> Result<()> {
    let images = if model.vision { image } else { None };
    generate(
        client,
        model,
        conversation,
        images.as_slice(),
        true,
        cancelled,
        receive,
    )
}

pub fn test_connection(model: &Model) -> Result<Value> {
    let mut model = model.clone();
    model.vision = false;
    model.max_tokens = if Format::of(&model) == Format::Gemini {
        96
    } else {
        16
    };
    let start = std::time::Instant::now();
    let mut text = String::new();
    generate(
        &client()?,
        &model,
        &[Message::new("user", "Reply with OK.".into())],
        &[] as &[&str],
        false,
        &AtomicBool::new(false),
        |delta| text.push_str(&delta),
    )?;
    let elapsed = start.elapsed().as_millis();
    Ok(json!({"ok":true,"model":model.name,"latencyMs":elapsed,"ms":elapsed,"sample":text}))
}

fn generate(
    client: &Client,
    model: &Model,
    conversation: &[Message],
    images: &[impl AsRef<str>],
    stream: bool,
    cancelled: &AtomicBool,
    mut receive: impl FnMut(String),
) -> Result<()> {
    let format = Format::of(model);
    let url = request_url(model, stream)?;
    let key = data::decrypt(&model.api_key_enc).context("无法解密模型 API Key")?;
    let mut request = client
        .post(url)
        .timeout(Duration::from_secs(if stream { 90 } else { 30 }))
        .json(&request_body(model, conversation, images, stream)?);
    request = match format {
        Format::Claude => request
            .header("anthropic-version", "2023-06-01")
            .header("x-api-key", key),
        Format::Gemini => request.header("x-goog-api-key", key),
        Format::OpenAi if !key.is_empty() => request.bearer_auth(key),
        _ => request,
    };
    if cancelled.load(Ordering::Relaxed) {
        return Ok(());
    }
    let response = request.send()?;
    if !response.status().is_success() {
        let status = response.status();
        let mut body = String::new();
        let _ = response.take(8192).read_to_string(&mut body);
        let details = serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|v| {
                v.pointer("/error/message")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_default();
        bail!("模型请求失败 ({status}) {}", search::shorten(&details, 320));
    }
    let stream = response
        .headers()
        .get("content-type")
        .and_then(|h| h.to_str().ok())
        .is_some_and(|s| s.contains("text/event-stream"));
    let mut got_answer = false;
    if stream {
        let mut reader = BufReader::new(response);
        let mut line = String::new();
        while !cancelled.load(Ordering::Relaxed) {
            line.clear();
            if reader.by_ref().take(1_000_000).read_line(&mut line)? == 0 {
                break;
            }
            let Some(data) = line.trim().strip_prefix("data:").map(str::trim) else {
                continue;
            };
            if data == "[DONE]" {
                break;
            }
            let mut value: Value =
                serde_json::from_str(data).context("模型返回了无效的流式数据")?;
            if let Some(error) = value.pointer("/error/message").and_then(Value::as_str) {
                bail!("{}", search::shorten(error, 320));
            }
            for text in texts(format, &mut value, true).filter(|s| !s.is_empty()) {
                got_answer = true;
                receive(text);
            }
            if format == Format::Claude && value["type"] == "message_stop" {
                break;
            }
        }
    } else {
        let mut value: Value = serde_json::from_reader(response.take(2_500_000))?;
        for text in texts(format, &mut value, false).filter(|s| !s.is_empty()) {
            got_answer = true;
            receive(text);
        }
    }
    if !got_answer && !cancelled.load(Ordering::Relaxed) {
        bail!("模型没有返回文本");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use std::{io::Write, net::TcpListener, path::Path};

    #[test]
    fn native_provider_protocols_support_custom_endpoints_and_images() -> Result<()> {
        let jpeg = image_url(&RgbaImage::from_pixel(
            19,
            11,
            image::Rgba([35, 56, 92, 255]),
        ))?;
        for (provider, from, expected_path, auth, chunk, expected) in [
            (
                "claude",
                "/relay/v1/messages",
                "/relay/v1/messages",
                "x-api-key",
                r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"Claude OK"}}"#,
                "Claude OK",
            ),
            (
                "gemini-native",
                "/relay/v1beta/models/test:generateContent?alt=json&project=local",
                "/relay/v1beta/models/test:streamGenerateContent?project=local&alt=sse",
                "x-goog-api-key",
                r#"{"candidates":[{"content":{"parts":[{"thought":true,"text":"hidden"},{"text":"Gemini OK"}]}}]}"#,
                "Gemini OK",
            ),
        ] {
            let server = TcpListener::bind("127.0.0.1:0")?;
            let model = Model {
                provider: provider.into(),
                url: format!("http://{}{from}", server.local_addr()?),
                name: "test".into(),
                api_key_enc: data::encrypt("mock-only")?,
                ..Model::default()
            };
            let task = std::thread::spawn(move || -> Result<()> {
                let (mut socket, _) = server.accept()?;
                socket.set_read_timeout(Some(Duration::from_secs(3)))?;
                let mut reader = BufReader::new(&mut socket);
                let mut line = String::new();
                reader.read_line(&mut line)?;
                assert_eq!(line.split_whitespace().nth(1), Some(expected_path));
                let mut headers = String::new();
                loop {
                    line.clear();
                    if reader.read_line(&mut line)? == 0 || line == "\r\n" {
                        break;
                    }
                    headers.push_str(&line.to_ascii_lowercase());
                }
                assert!(headers.contains(&format!("{auth}: mock-only")));
                let size = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .context("length")?
                    .trim()
                    .parse()?;
                let mut input = vec![0; size];
                reader.read_exact(&mut input)?;
                let body: Value = serde_json::from_slice(&input)?;
                let data = if provider == "claude" {
                    assert!(headers.contains("anthropic-version: 2023-06-01"));
                    assert_eq!(body["system"], "system");
                    assert_eq!(
                        body["messages"][0]["content"][1]["source"]["media_type"],
                        "image/jpeg"
                    );
                    &body["messages"][0]["content"][1]["source"]["data"]
                } else {
                    assert_eq!(body["systemInstruction"]["parts"][0]["text"], "system");
                    &body["contents"][0]["parts"][1]["inline_data"]["data"]
                };
                let bytes = STANDARD.decode(data.as_str().context("JPEG is missing")?)?;
                let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg)?;
                assert_eq!((image.width(), image.height()), (19, 11));
                let output = format!("data: {chunk}\n\n");
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{output}",
                    output.len()
                )?;
                Ok(())
            });
            let client = Client::builder().no_proxy().build()?;
            let mut output = String::new();
            generate(
                &client,
                &model,
                &[
                    Message::new("system", "system".into()),
                    Message::new("user", "check".into()),
                ],
                std::slice::from_ref(&jpeg),
                true,
                &AtomicBool::new(false),
                |text| output.push_str(&text),
            )?;
            task.join().expect("mock provider failed")?;
            assert_eq!(output, expected);
        }
        Ok(())
    }

    #[test]
    fn search_plugin_and_streaming_model_use_local_endpoints() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let worker = std::thread::spawn(move || -> Result<()> {
            for (prefix, content_type, content) in [
                (
                    "GET /search?query=",
                    "application/json",
                    r#"{"items":[{"name":"Matching result","link":"https://example.com/"}]}"#,
                ),
                (
                    "POST /v1/chat/completions ",
                    "text/event-stream",
                    "data: {\"choices\":[{\"delta\":{\"content\":\"Ready\"}}]}\n\ndata: [DONE]\n\n",
                ),
            ] {
                let (mut conn, _) = listener.accept()?;
                conn.set_read_timeout(Some(Duration::from_secs(3)))?;
                let mut reader = BufReader::new(&mut conn);
                let mut line = String::new();
                reader.read_line(&mut line)?;
                assert!(line.starts_with(prefix), "{line}");
                let mut length = 0;
                loop {
                    line.clear();
                    if reader.read_line(&mut line)? == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse()?;
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body)?;
                if length > 0 {
                    let body: Value = serde_json::from_slice(&body)?;
                    assert_eq!(body["model"], "mock");
                }
                write!(
                    conn,
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{content}",
                    content.len()
                )?;
            }
            Ok(())
        });
        let dir = tempfile::tempdir()?;
        let write_plugin =
            |dir: &Path| {
                std::fs::write(dir.join("local.json"), json!({
            "id":"local","name":"Local","version":1,"endpoint":format!("{endpoint}/search"),
            "query_param":"query","results":"/items","title":"/name","url":"/link",
        }).to_string())
            };
        write_plugin(dir.path())?;
        let (mut plugins, errors) = search::discover(dir.path())?;
        assert!(errors.is_empty());
        let client = search::client()?;
        let hits = search::run(
            &client,
            &search::Source::Plugin(plugins.remove(0)),
            "屏幕",
            None,
        )?;
        assert_eq!(hits[0].title, "Matching result");
        let model = Model {
            url: format!("{endpoint}/v1"),
            name: "mock".into(),
            ..Model::default()
        };
        let mut output = String::new();
        ask(
            &client,
            &model,
            &[Message::new("user", "test".into())],
            &[],
            &AtomicBool::new(false),
            |part| output.push_str(&part),
        )?;
        assert_eq!(output, "Ready");
        worker.join().expect("local test server panicked")?;
        Ok(())
    }
}
