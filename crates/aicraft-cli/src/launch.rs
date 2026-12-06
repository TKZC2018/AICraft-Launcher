//! `launch`：真正启动游戏，以及启动前那些「要不要再问一句」的小事。
//!
//! 提示记录（notice_*）也放这儿：它唯一的用处就是决定启动时要不要弹窗。

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use aicraft_core::java;
use aicraft_core::launch::{self, LaunchConfig};
use aicraft_core::rules::RuleContext;

use crate::inspect::{load_version, manual_java_paths, pick_client_jar};
use crate::login::resolve_account;
use crate::opts::{java_mismatch, Args, JavaMismatch};

/// 已提示过的事件记录文件位置。
///
/// 优先放在 game_dir 下的启动器私有目录，这样「换一个 .minecraft」就等于
/// 全新开始，符合直觉。但如果 game_dir 不可写（只读盘、权限受限、
/// 被沙箱限制），退回用户级配置目录——记录提示这件事本身不该因为
/// 游戏目录只读而失效，否则每次启动都会重复弹窗，反而更烦。
fn notice_log_path(game_dir: &Path) -> PathBuf {
    let local = game_dir.join("aicraft").join("notices.txt");
    if local_can_write(game_dir) {
        return local;
    }
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("aicraft").join("notices.txt")
}

/// 探测某个目录下能否创建文件。
///
/// 用「创建再删掉」的试探，比看只读属性可靠：目录可能因为没有写入 ACL、
/// 或是网络盘/沙箱限制而不可写，这些情况属性位看不出来。
fn local_can_write(dir: &Path) -> bool {
    let probe_dir = dir.join("aicraft");
    if std::fs::create_dir_all(&probe_dir).is_err() {
        return false;
    }
    let probe = probe_dir.join(".write-probe");
    let ok = std::fs::write(&probe, b"x").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// 该提示是否已经展示过。
fn notice_seen(game_dir: &Path, key: &str) -> bool {
    let path = notice_log_path(game_dir);
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    text.lines().any(|line| line.trim() == key)
}

/// 记录一条已展示的提示。
///
/// 写失败不影响启动——提示记录是纯优化，不是功能。
fn record_notice(game_dir: &Path, key: &str) {
    let path = notice_log_path(game_dir);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(f, "{}", key);
    }
}

pub(crate) fn cmd_launch(args: &[String]) -> i32 {
    if args.len() < 2 {
        eprintln!("用法: aicraft launch <game_dir> <version> [选项]");
        return 2;
    }
    let game_dir = PathBuf::from(&args[0]);
    let version_name = args[1].clone();

    // None = 没点名，按账号文件里的来；Some = 玩家明确要这个名字。
    let mut username: Option<String> = None;
    let mut java_path: Option<PathBuf> = None;
    let mut xmx: u32 = 4096;
    let mut dry_run = false;
    let mut show_cmd = false;
    // 手动指定的 Java 与版本要求不符时，默认拒绝启动 —— 和界面那边一个口径。
    let mut allow_java_mismatch = false;
    // None = 自动探测；Some(true) = 强制隔离；Some(false) = 强制共享
    let mut isolate_flag: Option<bool> = None;

    let mut cursor = Args::new(args);
    // 前两个是位置参数（game_dir 与版本名），游标从它们后面开始。
    cursor.advance();
    cursor.advance();
    while let Some(arg) = cursor.peek() {
        match arg {
            "--username" => {
                let value = match cursor.value("--username") {
                    Ok(v) => v,
                    Err(code) => return code,
                };
                // 空名字进服会被服务端踢回来，且报错跟本启动器毫无关系。
                if value.trim().is_empty() {
                    eprintln!("--username 不能是空名字");
                    return 2;
                }
                username = Some(value.trim().to_string());
            }
            "--java" => match cursor.value("--java") {
                Ok(v) => java_path = Some(PathBuf::from(v)),
                Err(code) => return code,
            },
            "--allow-java-mismatch" => allow_java_mismatch = true,
            // 0 会让 JVM 起不来，超大的数字会让分配当场失败；
            // 和实例配置的钳制范围保持一致，免得两处口径不同。
            "--xmx" => match cursor.clamped("--xmx", 512, 65536, "（MB）") {
                Ok(m) => xmx = m,
                Err(code) => return code,
            },
            "--dry-run" => dry_run = true,
            "--show-cmd" => show_cmd = true,
            "--isolate" => isolate_flag = Some(true),
            "--no-isolate" => isolate_flag = Some(false),
            other => {
                eprintln!("未知选项: {}", other);
                return 2;
            }
        }
        cursor.advance();
    }

    let (resolved, _raw, _) = match load_version(&game_dir, &version_name) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{}", e);
            return 1;
        }
    };

    // 选 Java
    let needed = resolved.java_version.major_version.unwrap_or(17);
    let mut java_notice: Option<String> = None;
    let runtime = match &java_path {
        Some(p) => match java::probe_java(p) {
            Some(mut r) => {
                r.source = "手动指定".into();
                // 只是「低于」就放行是不够的：老 Java 遇到新字节码，游戏会在
                // 渲染线程里炸出一句 UnsupportedClassVersionError，报错离原因很远。
                // 和界面一样先拦一下，玩家真要坚持就加 --allow-java-mismatch。
                match java_mismatch(needed, r.major_version, allow_java_mismatch) {
                    JavaMismatch::Fine => {}
                    JavaMismatch::Refused => {
                        eprintln!(
                            "手动指定的 Java {} 与该版本要求的 Java {} 不符，已停止启动。",
                            r.major_version, needed
                        );
                        eprintln!(
                            "  --java 换一份 Java {} 的路径，或加 --allow-java-mismatch 仍然用这一份。",
                            needed
                        );
                        return 1;
                    }
                    JavaMismatch::ForcedOn => eprintln!(
                        "注意: 手动指定的 Java {} 与该版本要求的 Java {} 不符，按你的要求继续",
                        r.major_version, needed
                    ),
                }
                r
            }
            None => {
                eprintln!("无法从 {} 读取 Java 版本", p.display());
                return 1;
            }
        },
        None => {
            let runtimes = java::detect_all_for(Some(&game_dir), &manual_java_paths());
            match java::pick_java_choice(&runtimes, needed) {
                Some((r, choice)) => {
                    if let Some(text) = choice.notice() {
                        java_notice = Some(text);
                    }
                    r.clone()
                }
                None => {
                    eprintln!("找不到满足 Java {} 的运行时", needed);
                    eprintln!("已探测到:");
                    for r in &runtimes {
                        eprintln!("  Java {} {}", r.major_version, r.path.display());
                    }
                    return 1;
                }
            }
        }
    };

    let client_jar = pick_client_jar(&game_dir, &resolved);

    // 实例隔离：默认按版本目录里有没有用户数据自动判断，
    // 也可以用 --isolate / --no-isolate 强制。
    let mode = match isolate_flag {
        Some(true) => aicraft_core::InstanceMode::Isolated,
        Some(false) => aicraft_core::InstanceMode::Shared,
        None => aicraft_core::detect_mode(&game_dir, &version_name),
    };
    if mode == aicraft_core::InstanceMode::Isolated && isolate_flag == Some(true) {
        // 强制隔离时把目录结构建出来
        let _ = aicraft_core::ensure_instance(&game_dir, &version_name);
    }

    // 调优开关是玩家在设置里定的，命令行也照办，免得两边跑出两种命令行。
    let settings = aicraft_core::settings::Settings::load_or_default(
        &aicraft_core::settings::default_path(),
    );
    let mut cfg = LaunchConfig::new(&game_dir);
    cfg = cfg.with_instance_mode(&game_dir, &version_name, mode);
    cfg.client_jar = client_jar;
    cfg.max_memory_mb = Some(xmx);
    // 命令行工具也跟着设置走：关掉调优就和界面一样只传 -Xmx。
    cfg.java_major = if settings.tune_jvm {
        Some(runtime.major_version)
    } else {
        None
    };
    if let Some(major) = cfg.java_major {
        println!("{}", aicraft_core::describe_tuning(major, xmx));
    }

    // Java 版本对不上时的提示：同一个版本只提示一次。
    //
    // 判断依据是「用户是否已经知道这件事」，而不是「是否每次启动」。
    // 反复弹同样的提示只会让人习惯性忽略，反而掩盖真正的新问题。
    // 用户升级 Java 或换版本后会重新评估，所以记录按 (版本 id, 所需 Java,
    // 实际 Java) 三元组存，任一变化都会再次提示。
    if let Some(notice) = &java_notice {
        let key = format!(
            "{}|{}|{}",
            version_name, needed, runtime.major_version
        );
        if !notice_seen(&game_dir, &key) {
            eprintln!();
            eprintln!("─────────────────────────────────────────────");
            eprintln!("  Java 版本提示");
            eprintln!("─────────────────────────────────────────────");
            for line in notice.lines() {
                eprintln!("  {}", line);
            }
            eprintln!("─────────────────────────────────────────────");
            eprintln!();
            record_notice(&game_dir, &key);
        }
    }

    // natives 目录：每个版本一个独立目录，避免不同版本的 dll 互相污染。
    // 直接复用 versions/<id>/natives-lib 会随卸载版本一起消失，但换来的是
    // 切换版本时绝不会加载到错误的 dll —— 这类崩溃（0xc0000005）极难排查。
    let natives_dir = game_dir
        .join("versions")
        .join(&version_name)
        .join("natives-lib");
    cfg.natives_dir = natives_dir.clone();

    // 日志配置：若版本要求，且文件已存在就带上
    if let Some(logging) = &resolved.logging {
        if let Some(file) = &logging.file {
            if let Some(path) = &file.path {
                let p = game_dir.join("assets").join("log_configs").join(
                    Path::new(path)
                        .file_name()
                        .unwrap_or_default(),
                );
                if p.is_file() {
                    cfg.logging_file = Some(p);
                }
            }
        }
    }

    // 启动前校准账号：已保存的正版会话过期就自动续期，失败才退回离线。
    let (account, account_note) = resolve_account(username.as_deref());
    if let Some(note) = &account_note {
        eprintln!("{}", note);
    }
    let plan = launch::build_plan(&resolved, &account, &cfg);

    let mut cmd = Command::new(&runtime.path);
    for a in plan.to_argv() {
        cmd.arg(a);
    }
    // 进程工作目录也跟着实例走：模组/配置里有不少相对路径，
    // 落在 .minecraft 根会让它们写错地方。
    cmd.current_dir(&cfg.game_dir);
    cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());

    if show_cmd || dry_run {
        println!("Java: {} (Java {})", runtime.path.display(), runtime.major_version);
        println!("工作目录: {} [{}]", cfg.game_dir.display(), mode.as_str());
        println!("\n命令行:");
        // 令牌不打印：`--show-cmd` 的输出常常被直接贴进求助帖或截图。
        let shown = aicraft_core::redact::redact_argv(&plan.to_argv());
        println!("\"{}\" {}", runtime.path.display(), shown.join(" "));
    }

    if dry_run {
        println!("\n(dry-run，未真正启动)");
        return 0;
    }

    // 解压 natives。必须在启动前完成：缺 dll 会以
    // UnsatisfiedLinkError 的形式在渲染线程里炸掉，报错离根因很远。
    let ctx = RuleContext::current();
    let natives = launch::natives_to_extract(&resolved, &ctx, &cfg);
    if !natives.is_empty() {
        // 落点听计划的：26.2+ 的清单要求 dll 在 `${natives_directory}/java`。
        println!("解压 natives -> {}", plan.natives_dir.display());
        match aicraft_core::extract_natives(&natives, &plan.natives_dir) {
            Ok(report) => {
                if report.extracted > 0 || report.overwritten > 0 {
                    println!(
                        "  解压 {} 个文件（覆盖 {}，跳过 {}）",
                        report.extracted, report.overwritten, report.skipped
                    );
                } else {
                    println!("  已是最新，无需解压");
                }
            }
            Err(e) => {
                eprintln!("natives 解压失败: {}", e);
                return 1;
            }
        }
    }

    println!("正在启动 {} …", version_name);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("启动失败: {}", e);
            return 1;
        }
    };
    match child.wait() {
        Ok(status) => {
            println!("游戏进程退出: {}", status);
            if status.success() {
                0
            } else {
                status.code().unwrap_or(1)
            }
        }
        Err(e) => {
            eprintln!("等待进程失败: {}", e);
            1
        }
    }
}
