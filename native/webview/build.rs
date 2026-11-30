use std::{
    collections::BTreeMap,
    env, fs,
    ops::Range,
    path::{Path, PathBuf},
};

fn render_bubble_icons(crate_dir: &Path, output: &Path) {
    use resvg::{
        tiny_skia::{Pixmap, Transform},
        usvg::{Options, Tree},
    };

    // Bake DPI variants at build time so the native toolbar needs no SVG engine.
    const MAX_SIZE: u32 = 64;
    for icon in ["capture", "clipboard", "history"] {
        let path = crate_dir.join("assets/bubble").join(format!("{icon}.svg"));
        println!("cargo:rerun-if-changed={}", path.display());
        let svg = fs::read(&path).unwrap();
        let tree = Tree::from_data(&svg, &Options::default())
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        let mut masks = Vec::new();
        for size in 1..=MAX_SIZE {
            let mut pixmap = Pixmap::new(size, size).unwrap();
            let scale = size as f32 / tree.size().width();
            resvg::render(
                &tree,
                Transform::from_scale(scale, scale),
                &mut pixmap.as_mut(),
            );
            masks.extend(pixmap.data().chunks_exact(4).map(|pixel| pixel[3]));
        }
        fs::write(output.join(format!("bubble-{icon}.alpha")), masks).unwrap();
    }
    fs::write(output.join("bubble-icon-size.rs"), format!("{MAX_SIZE}")).unwrap();
}

fn main() {
    let crate_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let source = env::var_os("FLOATASK_UI_SOURCE").map(PathBuf::from);
    let overrides = source.is_none().then(|| crate_dir.join("ui"));
    let source = source.unwrap_or_else(|| {
        let repo_root = crate_dir.join("../..");
        if repo_root.join("src/renderer").is_dir() && repo_root.join("resources").is_dir() {
            repo_root
        } else {
            crate_dir.join("ui")
        }
    });
    if let Some(overrides) = &overrides {
        println!("cargo:rerun-if-changed={}", overrides.display());
    }
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    render_bubble_icons(&crate_dir, &output);
    println!("cargo:rerun-if-changed=assets/floatask.rc");
    println!("cargo:rerun-if-changed=assets/floatask.ico");
    embed_resource::compile("assets/floatask.rc", embed_resource::NONE)
        .manifest_required()
        .unwrap();
    println!("cargo:rerun-if-env-changed=FLOATASK_UI_SOURCE");
    let mut assets = BTreeMap::new();
    for folder in [
        "src/renderer",
        "src/renderer/assets",
        "src/shared",
        "resources",
        "resources/fonts",
    ] {
        let path = source.join(folder);
        println!("cargo:rerun-if-changed={}", path.display());
        let mut entries: Vec<_> = fs::read_dir(&path)
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
            .map(|x| x.unwrap().path())
            .collect();
        entries.sort();
        for entry in entries {
            if entry.is_file()
                && matches!(
                    entry.extension().and_then(|x| x.to_str()),
                    Some("html" | "js" | "css" | "png" | "ico" | "ttf" | "svg")
                )
            {
                let name = entry.file_name().unwrap().to_string_lossy().into_owned();
                if (folder == "src/renderer"
                    && (name.starts_with("bubble.") || name.starts_with("selection.")))
                    || (folder == "resources/fonts" && name == "MiSans.ttf")
                {
                    continue;
                }
                let entry = overrides
                    .as_ref()
                    .map(|root| root.join(folder).join(&name))
                    .filter(|path| path.is_file())
                    .unwrap_or(entry);
                let adapted = match (
                    folder,
                    name.as_str(),
                    entry.extension().and_then(|x| x.to_str()),
                ) {
                    ("src/renderer", "font-utils.js", _) => Some(
                        fs::read_to_string(&entry)
                            .unwrap()
                            .replace("floatask-font://font/", "/fonts/"),
                    ),
                    ("src/renderer", "theme.js", _) => Some(
                        fs::read_to_string(&entry).unwrap()
                            .replace("const cached = cachedTheme();", "const cached = api?.initialTheme ? null : cachedTheme();")
                            .replace("rememberTheme(theme);", "if (!global.floatask?.initialTheme) rememberTheme(theme);")
                            .replace("(await api.getSettings()).theme", "api.initialTheme || (await api.getSettings()).theme")
                            .replace("if (payload.theme) apply(payload.theme);",
                                "apply(payload.theme || resolveTheme(preference, systemPrefersDark()));"),
                    ),
                    ("src/renderer", "theme.css", _) => {
                        Some(fs::read_to_string(&entry).unwrap().replace(
                            "\"Liter\", \"MiSans\", \"Segoe UI Variable Text\"",
                            "\"Liter\", \"Segoe UI Variable Text\"",
                        ))
                    }
                    (_, _, Some("html")) => Some(
                        fs::read_to_string(&entry)
                            .unwrap()
                            .replace("data: floatask-font:", "data: 'self'"),
                    ),
                    _ => None,
                };
                let entry = if let Some(content) = adapted {
                    let generated = output.join(folder).join(&name);
                    fs::create_dir_all(generated.parent().unwrap()).unwrap();
                    fs::write(&generated, content).unwrap();
                    generated
                } else {
                    entry
                };
                assets.insert(format!("/{folder}/{name}"), entry);
            }
        }
    }
    let bundled = bundle_settings_assets(&mut assets, &output);
    let mut result =
        String::from("pub fn asset(path: &str) -> Option<&'static [u8]> { Some(match path {\n");
    for (url, path) in &assets {
        if let Some((bundle, range)) = bundled.get(url) {
            let path = assets[*bundle].canonicalize().unwrap();
            result.push_str(&format!(
                "{url:?} => const {{ include_bytes!({:?}).split_at({}).0.split_at({}).1 }},\n",
                path.to_string_lossy(),
                range.end,
                range.start,
            ));
        } else {
            result.push_str(&format!(
                "{url:?} => include_bytes!({:?}),\n",
                path.canonicalize().unwrap().to_string_lossy()
            ));
        }
    }
    result.push_str("_ => return None }) }");
    fs::write(output.join("assets.rs"), result).unwrap();
}

fn bundle_settings_assets(
    assets: &mut BTreeMap<String, PathBuf>,
    output: &Path,
) -> BTreeMap<String, (&'static str, Range<usize>)> {
    const SETTINGS: &str = "/src/renderer/settings.html";
    const SCRIPT_BUNDLE: &str = "/src/renderer/settings.bundle.js";
    const STYLES: [&str; 4] = ["theme.css", "ornaments.css", "controls.css", "settings.css"];
    const SCRIPTS: [&str; 3] = [
        "../shared/hotkeys.js",
        "settings-advanced.js",
        "settings.js",
    ];
    let mut html = fs::read_to_string(&assets[SETTINGS]).unwrap();
    // Keep standalone URLs available while sharing their bytes with the bundles.
    let mut bundled = BTreeMap::new();
    let scripts = SCRIPTS
        .map(|name| format!("<script src=\"{name}\"></script>"))
        .join("");
    if html.matches(&scripts).count() == 1 {
        let mut js = String::new();
        for (index, name) in SCRIPTS.into_iter().enumerate() {
            let url = if let Some(shared) = name.strip_prefix("../") {
                format!("/src/{shared}")
            } else {
                format!("/src/renderer/{name}")
            };
            if index != 0 {
                js.push_str("\n;\n");
            }
            let start = js.len();
            js.push_str(&fs::read_to_string(&assets[&url]).unwrap());
            bundled.insert(url, (SCRIPT_BUNDLE, start..js.len()));
        }
        let path = output.join("settings.bundle.js");
        fs::write(&path, js).unwrap();
        html = html.replace(&scripts, "<script src=\"settings.bundle.js\"></script>");
        assets.insert(SCRIPT_BUNDLE.into(), path);
    }
    let tags = STYLES.map(|name| format!("<link rel=\"stylesheet\" href=\"{name}\">"));
    // Bundle only contiguous tags so a custom UI source keeps its ordering.
    let styles = format!("{}\n  {}", tags[..3].join(""), tags[3]);
    let styles_crlf = styles.replace('\n', "\r\n");
    if let Some(block) = [&styles, &styles_crlf]
        .into_iter()
        .find(|block| html.matches(block.as_str()).count() == 1)
    {
        let mut css = String::from("<style>\n");
        let mut ranges = Vec::new();
        let offset = html.find(block.as_str()).unwrap();
        for name in STYLES {
            let url = format!("/src/renderer/{name}");
            let start = offset + css.len();
            css.push_str(&fs::read_to_string(&assets[&url]).unwrap());
            ranges.push((url, (SETTINGS, start..offset + css.len())));
            css.push('\n');
        }
        if html.contains("style-src 'self' 'unsafe-inline'")
            && !css.to_ascii_lowercase().contains("</style")
        {
            css.push_str("</style>");
            html.replace_range(offset..offset + block.len(), &css);
            bundled.extend(ranges);
        }
    }
    let page = output.join("settings-bundled.html");
    fs::write(&page, html).unwrap();
    assets.insert(SETTINGS.into(), page);
    bundled
}
