use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

fn mime_for_path(rel: &str) -> &'static str {
    let lower = rel.to_ascii_lowercase();
    if lower.ends_with(".html") || lower.ends_with(".htm") {
        "text/html; charset=utf-8"
    } else if lower.ends_with(".js") || lower.ends_with(".mjs") {
        "application/javascript; charset=utf-8"
    } else if lower.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if lower.ends_with(".json") {
        "application/json; charset=utf-8"
    } else if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".svg") {
        "image/svg+xml"
    } else if lower.ends_with(".ico") {
        "image/x-icon"
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else if lower.ends_with(".woff2") {
        "font/woff2"
    } else if lower.ends_with(".woff") {
        "font/woff"
    } else if lower.ends_with(".wasm") {
        "application/wasm"
    } else {
        "application/octet-stream"
    }
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut items: Vec<_> = entries.flatten().collect();
    items.sort_by_key(|e| e.file_name());
    for entry in items {
        let path = entry.path();
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            collect_files(root, &path, out);
        } else if meta.is_file() {
            if let Ok(rel) = path.strip_prefix(root) {
                let rel_slash = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                out.push((rel_slash, path));
            }
        }
    }
}

fn main() {
    println!("cargo:rerun-if-env-changed=FLOCK_WEB_DIST_DIR");
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let dist_dir = env::var_os("FLOCK_WEB_DIST_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest_dir.join("../../apps/flock-desktop/dist"));

    println!("cargo:rerun-if-changed={}", dist_dir.display());

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let dest = out_dir.join("embedded_web_ui.rs");
    let mut file = fs::File::create(&dest).expect("failed to create embedded_web_ui.rs");

    if dist_dir.join("index.html").is_file() {
        let mut assets = Vec::new();
        collect_files(&dist_dir, &dist_dir, &mut assets);
        assets.sort_by(|a, b| a.0.cmp(&b.0));

        writeln!(file, "pub const WEB_UI_EMBEDDED: bool = true;").unwrap();
        writeln!(
            file,
            "pub fn lookup_embedded_asset(path: &str) -> Option<(&'static [u8], &'static str)> {{"
        )
        .unwrap();
        writeln!(file, "    match path {{").unwrap();
        for (rel, full_path) in &assets {
            let canon = fs::canonicalize(full_path).unwrap_or_else(|_| full_path.clone());
            let canon_str = canon.display().to_string();
            println!("cargo:rerun-if-changed={canon_str}");
            let mime = mime_for_path(rel);
            let escaped_rel = rel.escape_default();
            let escaped_path = canon_str.escape_default();
            writeln!(
                file,
                "        \"{escaped_rel}\" => Some((include_bytes!(\"{escaped_path}\").as_slice(), \"{mime}\")),"
            )
            .unwrap();
        }
        writeln!(file, "        _ => None,").unwrap();
        writeln!(file, "    }}").unwrap();
        writeln!(file, "}}").unwrap();
    } else {
        writeln!(file, "pub const WEB_UI_EMBEDDED: bool = false;").unwrap();
        writeln!(
            file,
            "pub fn lookup_embedded_asset(_path: &str) -> Option<(&'static [u8], &'static str)> {{ None }}"
        )
        .unwrap();
    }
}
