//! `verify`：校验资源与库的完整性。

use std::path::{Path, PathBuf};

use aicraft_core::rules::RuleContext;

use crate::inspect::load_version;

/// 载入版本并跑校验，返回报告。
pub(crate) fn run_verify(
    game_dir: &Path,
    version_name: &str,
    mode: aicraft_core::VerifyMode,
) -> Result<aicraft_core::VerifyReport, String> {
    let (resolved, _, _) = load_version(game_dir, version_name)?;
    let ctx = RuleContext::current();
    Ok(aicraft_core::verify_version(
        game_dir,
        &resolved,
        &ctx,
        mode,
    ))
}

/// 打印校验报告。
pub(crate) fn print_report(report: &aicraft_core::VerifyReport, mode: aicraft_core::VerifyMode) {
    println!("检查 {} 个文件", report.checked);
    println!("  assets 正常: {}", report.assets_ok);
    println!("  库文件正常: {}", report.libs_ok);

    if report.is_clean() {
        println!("\n✅ 全部完整，无需补全");
        return;
    }

    println!("\n发现 {} 个问题:", report.total_problems());
    for (kind, count) in &report.counts {
        println!("  {}: {}", kind, count);
    }

    println!("\n--- 明细 ---");
    // 按类别分组，便于阅读；同类内部按路径排序
    for (kind, _) in &report.counts {
        println!("\n[{}]", kind);
        let mut items: Vec<_> = report.problems.iter().filter(|p| &p.kind == kind).collect();
        items.sort_by(|a, b| a.path.cmp(&b.path));
        for item in items.iter().take(20) {
            println!("  {}", item.reason.as_str());
            println!("      {}", item.path.display());
        }
        if items.len() > 20 {
            println!("  … 其余 {} 项", items.len() - 20);
        }
    }

    if mode == aicraft_core::VerifyMode::Existence {
        println!("\n提示: 加 --hash 可以连文件内容一起校验（较慢，但能发现损坏）");
    }
}

pub(crate) fn cmd_verify(args: &[String]) -> i32 {
    if args.len() < 2 {
        eprintln!("用法: aicraft verify <game_dir> <version> [--hash]");
        return 2;
    }
    let mut game_dir = None;
    let mut version_name = None;
    let mut use_hash = false;
    for a in args {
        match a.as_str() {
            "--hash" => use_hash = true,
            other => {
                if game_dir.is_none() {
                    game_dir = Some(PathBuf::from(other));
                } else if version_name.is_none() {
                    version_name = Some(other.to_string());
                }
            }
        }
    }
    let (Some(game_dir), Some(version_name)) = (game_dir, version_name) else {
        eprintln!("用法: aicraft verify <game_dir> <version> [--hash]");
        return 2;
    };

    let mode = if use_hash {
        aicraft_core::VerifyMode::Hash
    } else {
        aicraft_core::VerifyMode::Existence
    };

    println!(
        "校验 {} （{} 模式）…",
        version_name,
        if use_hash { "含哈希" } else { "仅存在性" }
    );

    let started = std::time::Instant::now();
    match run_verify(&game_dir, &version_name, mode) {
        Ok(report) => {
            println!();
            print_report(&report, mode);
            println!("\n耗时 {:.0} ms", started.elapsed().as_millis());
            if report.is_clean() {
                0
            } else {
                1
            }
        }
        Err(e) => {
            eprintln!("{}", e);
            1
        }
    }
}
