use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{
    Url,
    blocking::{Client, Response},
};
use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::Read,
    path::Path,
    time::Duration,
};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Hit {
    pub title: String,
    pub url: String,
    pub snippet: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub content: String,
}

#[derive(Clone)]
pub enum Source {
    Bing,
    Searxng(String),
    Plugin(Manifest),
    Off,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    version: u32,
    endpoint: String,
    query_param: String,
    #[serde(default)]
    params: BTreeMap<String, String>,
    results: String,
    title: String,
    url: String,
    #[serde(default)]
    snippet: Option<String>,
}

fn read_manifest(path: &Path) -> Result<Manifest> {
    if fs::metadata(path)?.len() > 64 * 1024 {
        bail!("清单过大");
    }
    let plugin: Manifest = serde_json::from_reader(fs::File::open(path)?)?;
    plugin.validate()?;
    Ok(plugin)
}

pub fn discover(dir: &Path) -> Result<(Vec<Manifest>, Vec<String>)> {
    fs::create_dir_all(dir)?;
    let mut paths = fs::read_dir(dir)?
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    paths.sort();
    let mut plugins = Vec::new();
    let mut errors = Vec::new();
    let mut ids = HashSet::new();
    for path in paths.into_iter().filter(|p| {
        p.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("json"))
    }) {
        let label = path.file_name().unwrap_or_default().to_string_lossy();
        match read_manifest(&path) {
            Ok(p) if ids.insert(p.id.clone()) => plugins.push(p),
            Ok(p) => errors.push(format!("{label} · 重复 ID {}", p.id)),
            Err(error) => errors.push(format!("{label} · {error}")),
        }
    }
    Ok((plugins, errors))
}

pub fn web_url(value: &str) -> Result<Url> {
    let url = Url::parse(value.trim()).context("URL 无效")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        bail!("请输入不含用户名和密码的 HTTP 或 HTTPS 地址");
    }
    Ok(url)
}

impl Manifest {
    fn validate(&self) -> Result<()> {
        if self.version != 1
            || self.id.is_empty()
            || self.id.len() > 64
            || !self
                .id
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
            || self.name.trim().is_empty()
            || self.query_param.trim().is_empty()
        {
            bail!("清单版本、ID、名称或查询参数无效");
        }
        web_url(&self.endpoint)?;
        for pointer in [&self.results, &self.title, &self.url]
            .into_iter()
            .chain(self.snippet.iter())
        {
            if !pointer.is_empty() && !pointer.starts_with('/') {
                bail!("字段映射需要 JSON Pointer");
            }
        }
        Ok(())
    }

    fn request_url(&self, query: &str) -> Result<Url> {
        let mut url = web_url(&self.endpoint)?;
        let pairs: Vec<_> = url
            .query_pairs()
            .into_owned()
            .filter(|(key, _)| key != &self.query_param && !self.params.contains_key(key))
            .collect();
        url.query_pairs_mut()
            .clear()
            .extend_pairs(pairs)
            .extend_pairs(
                self.params
                    .iter()
                    .filter(|(key, _)| *key != &self.query_param),
            )
            .append_pair(&self.query_param, query);
        Ok(url)
    }

    fn parse(&self, response: Value) -> Result<Vec<Hit>> {
        let rows = response
            .pointer(&self.results)
            .and_then(Value::as_array)
            .context("检索响应未包含清单指定的结果数组")?;
        Ok(rows
            .iter()
            .take(100)
            .filter_map(|row| {
                let get = |pointer: &str| row.pointer(pointer).and_then(Value::as_str);
                let title = get(&self.title)?;
                let url = web_url(get(&self.url)?).ok()?;
                let snippet = self
                    .snippet
                    .as_ref()
                    .and_then(|p| get(p))
                    .unwrap_or_default();
                Some(Hit {
                    title: shorten(title, 240),
                    url: url.into(),
                    snippet: shorten(snippet, 500),
                    content: String::new(),
                })
            })
            .collect())
    }
}

pub fn shorten(s: &str, max: usize) -> String {
    s.split_whitespace()
        .enumerate()
        .flat_map(|(index, word)| (index != 0).then_some(' ').into_iter().chain(word.chars()))
        .take(max)
        .collect()
}

pub fn client() -> Result<Client> {
    static CLIENT: std::sync::OnceLock<Client> = std::sync::OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client.clone());
    }
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(6))
        .timeout(Duration::from_secs(12))
        .pool_idle_timeout(Duration::from_secs(30))
        .pool_max_idle_per_host(2)
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) FloatAsk/0.4")
        .redirect(reqwest::redirect::Policy::limited(4))
        .build()?;
    Ok(CLIENT.get_or_init(|| client).clone())
}

const MAX_RESPONSE: u64 = 2_500_000;
fn body(response: Response) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    response
        .error_for_status()?
        .take(MAX_RESPONSE + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_RESPONSE {
        bail!("检索响应过大");
    }
    Ok(bytes)
}

fn html(client: &Client, url: Url, seconds: u64) -> Result<String> {
    let bytes = body(
        client
            .get(url)
            .timeout(Duration::from_secs(seconds))
            .send()?,
    )?;
    Ok(match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
    })
}

fn selector(s: &str) -> Selector {
    Selector::parse(s).expect("static CSS selector")
}

fn parse_html(html: &str, base: &Url, bing: bool) -> Vec<Hit> {
    let document = Html::parse_document(html);
    let (rows, links, snippets) = if bing {
        (
            "li.b_algo:not(.b_ad):not(.b_adLastChild)",
            "h2 a",
            ".b_caption p, p",
        )
    } else {
        (
            "div.result, div.result-op",
            "h3 a",
            ".c-abstract, .c-span-last",
        )
    };
    let link = selector(links);
    let snippet = selector(snippets);
    document
        .select(&selector(rows))
        .take(20)
        .filter_map(|r| {
            let a = r.select(&link).next()?;
            let u = base.join(a.attr("href")?).ok()?;
            let decoded = if bing
                && u.domain()
                    .is_some_and(|d| d == "bing.com" || d.ends_with(".bing.com"))
                && u.path() == "/ck/a"
            {
                u.query_pairs()
                    .find(|(key, _)| key == "u")
                    .and_then(|(_, value)| URL_SAFE_NO_PAD.decode(value.strip_prefix("a1")?).ok())
                    .and_then(|bytes| String::from_utf8(bytes).ok())
            } else {
                None
            };
            let url = web_url(decoded.as_deref().unwrap_or(u.as_str())).ok()?;
            Some(Hit {
                title: shorten(&a.text().collect::<String>(), 240),
                url: url.into(),
                snippet: r
                    .select(&snippet)
                    .next()
                    .map(|n| shorten(&n.text().collect::<String>(), 500))
                    .unwrap_or_default(),
                content: String::new(),
            })
        })
        .collect()
}

fn article(text: &str) -> String {
    let document = Html::parse_document(text);
    let mut seen = HashSet::new();
    let block = selector("h1,h2,h3,p,pre,blockquote");
    let root = document
        .select(&selector("article,main,[role=main]"))
        .next()
        .unwrap_or_else(|| document.root_element());
    let mut output = String::new();
    for node in root.select(&block) {
        let line = shorten(&node.text().collect::<String>(), 800);
        if line.chars().count() >= 16 && seen.insert(line.clone()) {
            output.push_str(&line);
            output.push('\n');
            if output.len() > 7500 {
                break;
            }
        }
    }
    output.chars().take(4500).collect()
}

pub fn run(
    client: &Client,
    source: &Source,
    query: &str,
    page_limit: Option<usize>,
) -> Result<Vec<Hit>> {
    let query = shorten(query, 280);
    if query.is_empty() {
        bail!("请输入检索词");
    }
    let mut hits = match source {
        Source::Off => bail!("当前检索源已关闭"),
        Source::Bing => {
            let mut url = web_url("https://cn.bing.com/search")?;
            url.query_pairs_mut()
                .append_pair("q", &query)
                .append_pair("count", "8");
            let hits = parse_html(&html(client, url.clone(), 8)?, &url, true);
            if hits.is_empty() {
                let mut url = web_url("https://www.baidu.com/s")?;
                url.query_pairs_mut().append_pair("wd", &query);
                html(client, url.clone(), 6)
                    .map(|text| parse_html(&text, &url, false))
                    .unwrap_or_default()
            } else {
                hits
            }
        }
        Source::Plugin(plugin) => plugin.parse(serde_json::from_slice(&body(
            client.get(plugin.request_url(&query)?).send()?,
        )?)?)?,
        Source::Searxng(base) => {
            let mut endpoint = web_url(base)?;
            let path = endpoint.path().trim_end_matches('/');
            if !path.ends_with("/search") {
                endpoint.set_path(&format!("{path}/search"));
            }
            let plugin = Manifest {
                id: "searxng".into(),
                name: "SearXNG".into(),
                version: 1,
                endpoint: endpoint.into(),
                query_param: "q".into(),
                params: BTreeMap::from([
                    ("format".into(), "json".into()),
                    ("language".into(), "zh-CN".into()),
                ]),
                results: "/results".into(),
                title: "/title".into(),
                url: "/url".into(),
                snippet: Some("/content".into()),
            };
            plugin.parse(serde_json::from_slice(&body(
                client.get(plugin.request_url(&query)?).send()?,
            )?)?)?
        }
    };
    let mut urls = HashSet::new();
    hits.retain(|r| !r.title.is_empty() && urls.insert(r.url.clone()));
    hits.truncate(6);
    if let Some(limit) = page_limit.filter(|_| matches!(source, Source::Bing | Source::Searxng(_)))
    {
        std::thread::scope(|scope| {
            for hit in hits.iter_mut().take(limit.min(4)) {
                scope.spawn(move || {
                    if let Ok(url) = web_url(&hit.url)
                        && let Ok(text) = html(client, url, 5)
                    {
                        hit.content = article(&text);
                    }
                });
            }
        });
    }
    Ok(hits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn searxng_uses_the_configured_path_and_fetches_one_article() -> Result<()> {
        use std::{
            io::{BufRead, BufReader, Write},
            net::TcpListener,
        };

        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = format!("http://{}", listener.local_addr()?);
        let search_base = format!("{address}/custom/search");
        let worker = std::thread::spawn(move || -> Result<()> {
            let hits = serde_json::json!({"results":[
                {"title":"First", "url":format!("{address}/first"), "content":"Snippet"},
                {"title":"Second", "url":format!("{address}/second"), "content":"Other snippet"}
            ]})
            .to_string();
            for (expected, body) in [
                (
                    "/custom/search?format=json&language=zh-CN&q=test",
                    hits.as_str(),
                ),
                (
                    "/first",
                    "<article><p>Full text from the first source.</p></article>",
                ),
            ] {
                let (mut stream, _) = listener.accept()?;
                stream.set_read_timeout(Some(Duration::from_secs(3)))?;
                let mut reader = BufReader::new(&mut stream);
                let mut line = String::new();
                reader.read_line(&mut line)?;
                assert_eq!(line.split_whitespace().nth(1), Some(expected));
                loop {
                    line.clear();
                    if reader.read_line(&mut line)? == 0 || line == "\r\n" {
                        break;
                    }
                }
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )?;
            }
            Ok(())
        });
        let hits = run(
            &Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(3))
                .build()?,
            &Source::Searxng(search_base),
            "test",
            Some(1),
        )?;
        worker.join().expect("SearXNG test server panicked")?;
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].content.trim(), "Full text from the first source.");
        assert!(hits[1].content.is_empty());
        Ok(())
    }

    #[test]
    fn plugin_maps_nested_json_and_encodes_queries() {
        let p: Manifest = serde_json::from_value(serde_json::json!({
            "id":"test","name":"Test","version":1,"endpoint":"http://localhost:1234/search?q=old",
            "query_param":"q","results":"/data/items","title":"/meta/title","url":"/url","snippet":"/summary"
        })).unwrap();
        p.validate().unwrap();
        let url = p.request_url("多屏 & DPI").unwrap();
        assert_eq!(
            url.query_pairs().collect::<Vec<_>>(),
            [("q".into(), "多屏 & DPI".into())]
        );
        let hits = p
            .parse(serde_json::json!({"data":{"items":[
                {"meta":{"title":"Result"},"url":"https://example.com/","summary":"Details"},
                {"meta":{"title":"Invalid"},"url":"file:///secret"}
            ]}}))
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].snippet, "Details");
    }
}
