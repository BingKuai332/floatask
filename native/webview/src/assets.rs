use std::{
    borrow::Cow,
    path::{Path, PathBuf},
};
use wry::http::{Request, Response, header};

include!(concat!(env!("OUT_DIR"), "/assets.rs"));

fn mime(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "png" => "image/png",
        "svg" => "image/svg+xml",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "ttc" => "font/collection",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}

pub fn resource(request: Request<Vec<u8>>, dir: &Path) -> Response<Cow<'static, [u8]>> {
    let path = request.uri().path();
    let response = Response::builder()
        .header(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static(mime(path)),
        )
        .header(
            header::X_CONTENT_TYPE_OPTIONS,
            header::HeaderValue::from_static("nosniff"),
        );
    let bytes = asset(path).map(Cow::Borrowed).or_else(|| {
        if let Some(name) = path.strip_prefix("/fonts/") {
            return custom_font(dir, name)
                .and_then(|file| std::fs::read(file).ok())
                .map(Cow::Owned);
        }
        None
    });
    match bytes {
        Some(bytes) => response.body(bytes).unwrap(),
        None => response
            .status(404)
            .body(Cow::Borrowed(&[] as &[u8]))
            .unwrap(),
    }
}

pub fn custom_font(dir: &Path, name: &str) -> Option<PathBuf> {
    if !name.starts_with("custom-")
        || !name
            .bytes()
            .all(|x| x.is_ascii_alphanumeric() || b"-._".contains(&x))
    {
        return None;
    }
    let path = dir.join("fonts").join(name);
    path.metadata()
        .ok()
        .filter(|m| m.is_file() && m.len() <= 35 * 1024 * 1024)?;
    Some(path)
}
