//! `list`：列出已装版本，以及各自要哪一版 Java。

use std::path::{Path, PathBuf};

use aicraft_core::version::parse_version;

/// 从给定 game_dir 读取所有版本目录名（含 JSON 的）。
fn list_versions(game_dir: &Path) -> Vec<(String, PathBuf)> {
    let versions_dir = game_dir.join("versions");
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(&versions_dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let name = match dir.file_name().and_then(|s| s.to_str()) {
            Some(n) => n.to_string(),
            None => continue,
        };
        // 约定：版本目录里的清单文件名与目录名一致
        let json = dir.join(format!("{}.json", name));
        if json.is_file() {
            out.push((name, json));
        } else if let Ok(inner) = std::fs::read_dir(&dir) {
            // 兜底：目录里任意一个 .json
            for f in inner.flatten() {
                let p = f.path();
                if p.extension().and_then(|e| e.to_str()) == Some("json") {
                    out.push((name, p));
                    break;
                }
            }
        }
    }
    out.sort_by_key(|a| a.0.to_lowercase());
    out
}

pub(crate) fn cmd_list(args: &[String]) -> i32 {
    let Some(game_dir) = args.first() else {
        eprintln!("缺少 game_dir");
        return 2;
    };
    let game_dir = PathBuf::from(game_dir);
    let versions = list_versions(&game_dir);
    if versions.is_empty() {
        eprintln!("在 {} 下没找到任何版本", game_dir.join("versions").display());
        return 1;
    }

    println!("发现 {} 个版本:\n", versions.len());
    println!("{:<28} {:>6}  {:<6}  主类", "版本", "Java", "实例");
    println!("{}", "-".repeat(96));
    for (name, json) in &versions {
        match std::fs::read_to_string(json).and_then(|t| {
            parse_version(&t).map_err(|e| std::io::Error::other(e.message))
        }) {
            Ok(raw) => {
                let java = raw
                    .java_version
                    .major_version
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "?".into());
                let mode = aicraft_core::detect_mode(&game_dir, name);
                let main = raw.main_class.clone().unwrap_or_default();
                let main_short = if main.len() > 40 {
                    format!("…{}", &main[main.len() - 39..])
                } else {
                    main
                };
                println!("{:<28} {:>6}  {:<6}  {}", name, java, mode.as_str(), main_short);
            }
            Err(e) => {
                println!("{:<28} {:>6}  {:<6}  <解析失败: {}>", name, "?", "?", e);
            }
        }
    }
    0
}
