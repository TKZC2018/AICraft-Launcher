//! `install`：下载并安装一个版本。

use std::path::PathBuf;

use aicraft_core::rules::RuleContext;

use crate::opts::Args;

pub(crate) fn cmd_install(args: &[String]) -> i32 {
    if args.len() < 2 {
        eprintln!("用法: aicraft install <game_dir> <version> [--name <实例名>] [--dry-run] [--jobs N]");
        return 2;
    }

    let mut positional: Vec<String> = Vec::new();
    let mut dry_run = false;
    let mut jobs = 8usize;
    let mut instance_name: Option<String> = None;

    let mut cursor = Args::new(args);
    while let Some(arg) = cursor.peek() {
        match arg {
            "--dry-run" => dry_run = true,
            "--name" => match cursor.value("--name") {
                Ok(v) => instance_name = Some(v.to_string()),
                Err(code) => return code,
            },
            "--jobs" => match cursor.positive("--jobs") {
                Ok(n) => jobs = n,
                Err(code) => return code,
            },
            other => positional.push(other.to_string()),
        }
        cursor.advance();
    }

    if positional.len() < 2 {
        eprintln!("用法: aicraft install <game_dir> <version> [--name <实例名>] [--dry-run] [--jobs N]");
        return 2;
    }
    let game_dir = PathBuf::from(positional[0].clone());
    let version = positional[1].clone();

    if let Some(name) = &instance_name {
        if !aicraft_core::install::is_valid_instance_name(name.trim()) {
            eprintln!(
                "实例名 '{}' 不合法：不能含 \\ / : * ? \" < > |，也不能是 . 或 ..",
                name
            );
            return 2;
        }
    }

    println!("正在拉取官方版本清单…");
    let manifest = match aicraft_core::install::fetch_manifest_in(Some(&game_dir)) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("{}", e);
            return 1;
        }
    };

    let Some(summary) = manifest.find(&version) else {
        eprintln!("官方清单里没有版本 '{}'", version);
        eprintln!("可用最新正式版: {}", manifest.latest_release.unwrap_or_default());
        eprintln!("提示: 用 `aicraft versions` 查看可安装的版本");
        return 1;
    };

    println!("目标版本: {} ({})", summary.id, summary.version_type);

    // 落盘目录名：没给 --name 就用官方版本号；给了就按实例名，
    // 这样同一个版本可以装成多份。
    let instance = instance_name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .unwrap_or(&version);
    if instance != version {
        println!("实例名: {}（官方 {}）", instance, version);
    }

    if !dry_run && aicraft_core::install::is_installed(&game_dir, instance) {
        println!("\n实例 '{}' 已存在。换个 --name 可以再装一份，或用 `aicraft repair` 补齐文件。", instance);
        return 0;
    }

    println!("下载版本清单…");
    let version_json = match aicraft_core::install::fetch_version_json_in(&summary.url, Some(&game_dir)) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{}", e);
            return 1;
        }
    };

    // 资源索引需要先拿到内容才能展开对象列表
    let parsed = match aicraft_core::version::parse_version(&version_json) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("解析版本清单失败: {}", e);
            return 1;
        }
    };

    let index_text = if let Some(url) = &parsed.asset_index.url {
        println!("下载资源索引…");
        // 索引只有几百 KB，直接读进内存；正式文件会在安装计划里
        // 作为 AssetIndex 条目落到 assets/indexes/ 下。
        match aicraft_core::transport::fetch_text(url) {
            Ok(t) => Some(t),
            Err(e) => {
                eprintln!("资源索引下载失败: {}", e);
                return 1;
            }
        }
    } else {
        None
    };

    let ctx = RuleContext::current();
    let plan = match aicraft_core::install::plan_install_as(
        &game_dir,
        &version_json,
        index_text.as_deref(),
        &ctx,
        Some(instance),
    ) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{}", e);
            return 1;
        }
    };

    println!("\n安装计划:");
    for (kind, n) in &plan.stats {
        println!("  {:<8} {}", kind.as_str(), n);
    }
    println!(
        "  合计 {} 个文件，约 {:.1} MB",
        plan.items.len(),
        plan.total_bytes as f64 / 1_048_576.0
    );

    if dry_run {
        println!("\n(dry-run，未实际下载)");
        return 0;
    }

    println!("\n开始安装（并发 {}）…", jobs);
    let started = std::time::Instant::now();
    let mut last_marker = 0usize;

    let report = match aicraft_core::install::execute_install(&plan, jobs, |ev| {
        if let aicraft_core::install::InstallProgress::Tick { done, total, bytes } = ev {
            // 每完成 5% 打印一次，避免刷屏
            let step = (total / 20).max(1);
            if done == total || done >= last_marker + step {
                last_marker = done;
                println!(
                    "  {}/{}  {:.1} MB",
                    done,
                    total,
                    bytes as f64 / 1_048_576.0
                );
            }
        }
    }) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("安装失败: {}", e);
            return 1;
        }
    };

    println!(
        "\n完成: 下载 {}，跳过 {}，失败 {}，共 {:.1} MB，耗时 {:.0} 秒",
        report.downloaded,
        report.skipped,
        report.failed,
        report.bytes as f64 / 1_048_576.0,
        started.elapsed().as_secs()
    );

    if report.failed > 0 {
        println!("\n失败明细:");
        for (path, msg) in report.failures.iter().take(10) {
            println!("  {}\n      {}", path.display(), msg);
        }
        return 1;
    }

    println!("\n✅ {} 安装完成", version);
    println!("现在可以运行: aicraft launch {} {}", game_dir.display(), version);
    0
}
