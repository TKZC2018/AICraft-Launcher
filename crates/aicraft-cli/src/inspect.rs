//! `inspect`：打印某个版本解析后的完整启动参数（不启动）。
//!
//! 这是「看透 core」的窗口：参数拼错了、规则没命中、classpath 少了一截，
//! 都先在这里看出来，而不是等游戏崩了再猜。

use std::path::{Path, PathBuf};

use aicraft_core::java;
use aicraft_core::launch::{self, Account, LaunchConfig};
use aicraft_core::resolve;
use aicraft_core::rules::RuleContext;

/// 加载并解析一个版本，返回 (ResolvedVersion, 旧格式参数)。
/// 设置文件里记着的手工 Java 路径。
///
/// 命令行没有「添加 Java 路径」的界面，但玩家可能在图形界面里加过 —— 挑
/// Java 时一并算上，免得同一个版本在界面里能启动、在这里却说找不到。
pub(crate) fn manual_java_paths() -> Vec<PathBuf> {
    let settings = aicraft_core::settings::Settings::load_or_default(
        &aicraft_core::settings::default_path(),
    );
    settings
        .java_paths
        .iter()
        .map(PathBuf::from)
        .collect()
}

pub(crate) fn load_version(
    game_dir: &Path,
    version_name: &str,
) -> Result<(resolve::ResolvedVersion, aicraft_core::version::RawVersion, PathBuf), String> {
    let json_path = game_dir
        .join("versions")
        .join(version_name)
        .join(format!("{}.json", version_name));

    // 走继承链：Forge / NeoForge / Fabric 的清单只写加载器差异，
    // 主类、库、资源索引都在父版本里，单解析本层会缺 jar 与 assetIndex。
    let chain = aicraft_core::version::load_chain_from_dir(game_dir, version_name)
        .map_err(|e| e.to_string())?;
    let raw = chain
        .last()
        .cloned()
        .ok_or_else(|| format!("版本 {} 的继承链是空的", version_name))?;

    let legacy = raw.minecraft_arguments.clone();
    let resolved = resolve::resolve(&chain)
        .map_err(|e| format!("合并失败: {}", e))?
        .with_legacy_arguments(legacy);

    Ok((resolved, raw, json_path))
}

pub(crate) fn cmd_inspect(args: &[String]) -> i32 {
    if args.len() < 2 {
        eprintln!("用法: aicraft inspect <game_dir> <version>");
        return 2;
    }
    let game_dir = PathBuf::from(&args[0]);
    let version_name = &args[1];

    let (resolved, raw, json_path) = match load_version(&game_dir, version_name) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{}", e);
            return 1;
        }
    };

    println!("清单: {}", json_path.display());
    println!("版本: {}", resolved.id);
    println!("主类: {}", resolved.main_class);
    println!(
        "Java: {}",
        resolved
            .java_version
            .major_version
            .map(|v| v.to_string())
            .unwrap_or_else(|| "未声明".into())
    );
    println!("资源索引: {}", resolved.asset_index.id);
    if let Some(vr) = &resolved.asset_index.virtual_root {
        println!("虚拟资源: {}", vr);
    }
    println!("库总数: {}", resolved.libraries.len());
    println!(
        "patches: {}",
        raw.patches
            .iter()
            .map(|p| format!("{}({})", p.id, p.priority))
            .collect::<Vec<_>>()
            .join(", ")
    );

    let ctx = RuleContext::current();
    let effective = resolved.effective_libraries(&ctx);
    println!("当前平台生效库: {}", effective.len());

    // 客户端 jar 位置
    let client_jar = pick_client_jar(&game_dir, &resolved);
    println!(
        "客户端 jar: {}",
        client_jar
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "<无>".into())
    );

    // 先挑 Java，再拼命令：调优参数要按挑中的版本补，顺序反了就补不出来。
    // 和界面同一套口径：常规位置 + 手工路径 + 官方启动器自带的那份。
    let runtimes = java::detect_all_for(Some(&game_dir), &manual_java_paths());
    let picked = resolved
        .java_version
        .major_version
        .and_then(|need| java::pick_java(&runtimes, need).cloned());

    let settings = aicraft_core::settings::Settings::load_or_default(
        &aicraft_core::settings::default_path(),
    );
    let mut cfg = LaunchConfig::new(&game_dir);
    let inspect_mode = aicraft_core::detect_mode(&game_dir, version_name);
    cfg = cfg.with_instance_mode(&game_dir, version_name, inspect_mode);
    cfg.client_jar = client_jar;
    cfg.max_memory_mb = Some(settings.memory_mb());
    cfg.java_major = if settings.tune_jvm {
        picked.as_ref().map(|r| r.major_version)
    } else {
        None
    };
    println!(
        "实例模式: {}（游戏目录 {}）",
        inspect_mode.as_str(),
        cfg.game_dir.display()
    );
    if let Some(major) = cfg.java_major {
        println!(
            "{}",
            aicraft_core::describe_tuning(major, settings.memory_mb())
        );
    }
    let account = Account::offline("Steve");
    let plan = launch::build_plan(&resolved, &account, &cfg);

    println!("\n--- classpath ({} 项) ---", plan.classpath.len());
    for p in plan.classpath.iter().take(10) {
        println!("  {}", p.display());
    }
    if plan.classpath.len() > 10 {
        println!("  … 其余 {} 项", plan.classpath.len() - 10);
    }

    println!("\n--- JVM 参数 ---");
    for a in &plan.jvm_args {
        println!("  {}", a);
    }
    println!("\n--- 游戏参数 ---");
    for a in &plan.game_args {
        println!("  {}", a);
    }

    // 检查关键文件是否存在
    println!("\n--- 完整性抽查 ---");
    let mut missing = 0;
    for p in &plan.classpath {
        if !p.is_file() {
            println!("  缺失: {}", p.display());
            missing += 1;
        }
    }
    if missing == 0 {
        println!("  classpath 内所有 jar 均存在");
    } else {
        println!("  共 {} 个 jar 缺失", missing);
    }

    // 该版本需要的 Java 是否可用
    if let Some(need) = resolved.java_version.major_version {
        println!("\n--- Java 匹配 ---");
        if runtimes.is_empty() {
            println!("  未探测到任何 Java");
        } else {
            for r in &runtimes {
                println!(
                    "  Java {:<3} {}  [{}]",
                    r.major_version,
                    r.path.display(),
                    r.source
                );
            }
            match &picked {
                Some(r) => println!(
                    "  -> 选用 Java {} ({})",
                    r.major_version,
                    r.path.display()
                ),
                None => println!("  -> 没有满足 Java {} 的运行时", need),
            }
        }
    }
    0
}

/// 决定客户端 jar 用哪个文件。 约定：`versions/<id>/<jar_id>.jar`。清单里 `jar` 字段若指向别的版本，
/// 说明复用父版本的 jar。
pub(crate) fn pick_client_jar(
    game_dir: &Path,
    resolved: &resolve::ResolvedVersion,
) -> Option<PathBuf> {
    let jar_id = resolved.jar_id.as_ref().unwrap_or(&resolved.id);
    let candidate = game_dir
        .join("versions")
        .join(jar_id)
        .join(format!("{}.jar", jar_id));
    if candidate.is_file() {
        return Some(candidate);
    }
    // 退一步：版本目录里任意 jar
    let dir = game_dir.join("versions").join(jar_id);
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) == Some("jar") {
                return Some(p);
            }
        }
    }
    None
}
