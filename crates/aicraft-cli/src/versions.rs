//! `versions`：列出官方可以装的版本。

use crate::opts::Args;

pub(crate) fn cmd_versions(args: &[String]) -> i32 {
    let mut include_snapshots = false;
    let mut limit = 30usize;

    let mut cursor = Args::new(args);
    while let Some(arg) = cursor.peek() {
        match arg {
            "--snapshots" => include_snapshots = true,
            "--limit" => match cursor.positive("--limit") {
                Ok(n) => limit = n,
                Err(code) => return code,
            },
            other => {
                eprintln!("未知选项: {}", other);
                return 2;
            }
        }
        cursor.advance();
    }

    println!("正在拉取官方版本清单…");
    let manifest = match aicraft_core::install::fetch_manifest() {
        Ok(m) => m,
        Err(e) => {
            eprintln!("{}", e);
            return 1;
        }
    };

    println!(
        "共 {} 个版本（最新正式版 {}，最新快照 {}）\n",
        manifest.versions.len(),
        manifest.latest_release.as_deref().unwrap_or("?"),
        manifest.latest_snapshot.as_deref().unwrap_or("?")
    );

    println!("{:<24} {:<10} 发布时间", "版本", "类型");
    println!("{}", "-".repeat(62));

    let mut shown = 0;
    for v in &manifest.versions {
        if !include_snapshots && v.version_type != "release" {
            continue;
        }
        let time = if v.release_time.len() >= 10 {
            &v.release_time[..10]
        } else {
            &v.release_time[..]
        };
        println!("{:<24} {:<10} {}", v.id, v.version_type, time);
        shown += 1;
        if shown >= limit {
            break;
        }
    }
    if !include_snapshots {
        println!("\n（只显示正式版，加 --snapshots 可看快照与旧版）");
    }
    0
}
