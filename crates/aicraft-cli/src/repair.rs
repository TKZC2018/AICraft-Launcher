//! `repair`：先校验，再补全缺的文件。

use std::path::PathBuf;

use crate::opts::Args;
use crate::verify::run_verify;

pub(crate) fn cmd_repair(args: &[String]) -> i32 {
    if args.len() < 2 {
        eprintln!("用法: aicraft repair <game_dir> <version> [--dry-run] [--jobs N]");
        return 2;
    }
    let mut game_dir = None;
    let mut version_name = None;
    let mut dry_run = false;
    let mut jobs = 6usize;

    let mut cursor = Args::new(args);
    while let Some(arg) = cursor.peek() {
        match arg {
            "--dry-run" => dry_run = true,
            "--jobs" => match cursor.positive("--jobs") {
                Ok(n) => jobs = n,
                Err(code) => return code,
            },
            other => {
                if game_dir.is_none() {
                    game_dir = Some(PathBuf::from(other));
                } else if version_name.is_none() {
                    version_name = Some(other.to_string());
                }
            }
        }
        cursor.advance();
    }

    let (Some(game_dir), Some(version_name)) = (game_dir, version_name) else {
        eprintln!("用法: aicraft repair <game_dir> <version> [--dry-run] [--jobs N]");
        return 2;
    };

    println!("校验 {} …", version_name);
    let report = match run_verify(&game_dir, &version_name, aicraft_core::VerifyMode::Existence) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{}", e);
            return 1;
        }
    };

    if report.is_clean() {
        println!("\n✅ 全部完整，无需补全");
        return 0;
    }

    println!("需要补全 {} 个文件", report.total_problems());
    for (kind, count) in &report.counts {
        println!("  {}: {}", kind, count);
    }

    let config = aicraft_core::RepairConfig {
        concurrency: jobs,
        dry_run,
        mirror: aicraft_core::Mirror::Official,
        limit_kbps: None,
    };

    if dry_run {
        println!("\n--- 将下载（未实际执行）---");
        for item in report.problems.iter().take(30) {
            match &item.url {
                Some(url) => println!("  {}\n      {}", item.path.display(), url),
                None => println!("  {}\n      (无下载地址，需手动处理)", item.path.display()),
            }
        }
        if report.problems.len() > 30 {
            println!("  … 其余 {} 项", report.problems.len() - 30);
        }
        return 0;
    }

    // 下载前清理损坏文件
    for item in &report.problems {
        if let Err(e) = aicraft_core::repair::prepare_for_download(item) {
            eprintln!("准备 {} 失败: {}", item.path.display(), e);
        }
    }

    println!("\n开始下载（并发 {}）…", jobs);
    let started = std::time::Instant::now();
    let result = aicraft_core::repair(&report.problems, &config);
    let elapsed = started.elapsed();

    println!("\n--- 结果 ---");
    println!("  下载成功: {}", result.downloaded);
    println!("  已存在跳过: {}", result.skipped);
    println!("  失败: {}", result.failed);
    if result.no_url > 0 {
        println!("  无下载地址: {}", result.no_url);
    }
    println!(
        "  传输 {} MB，耗时 {:.1} 秒",
        result.bytes as f64 / 1_048_576.0,
        elapsed.as_secs_f64()
    );

    if result.failed > 0 {
        println!("\n失败明细:");
        for r in &result.results {
            if let aicraft_core::repair::RepairOutcome::Failed { message } = &r.outcome {
                println!("  {}\n      {}", r.item.path.display(), message);
            }
        }
    }

    if result.no_url > 0 {
        println!("\n以下文件没有下载地址，需手动处理:");
        for r in &result.results {
            if matches!(r.outcome, aicraft_core::repair::RepairOutcome::NoUrl) {
                println!("  {}", r.item.path.display());
            }
        }
    }

    if result.is_success() {
        println!("\n✅ 补全完成");
        0
    } else {
        1
    }
}
