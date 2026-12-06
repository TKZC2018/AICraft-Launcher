//! aicraft 命令行入口。
//!
//! 现阶段只做三件事，目的是在没有 UI 的情况下把 core 的行为看透：
//!
//! - `list`    列出 .minecraft 下的版本及各自需要的 Java
//! - `inspect` 打印某个版本解析后的完整启动参数
//! - `launch`  真正启动游戏（默认 dry-run）
//!
//! 刻意做成 std-only，不引 clap。
//!
//! 每个子命令一个模块：从前 1665 行挤在一个文件里，改一个命令要滚过另外七个。
//! 现在这里只剩入口、帮助文本和分派表，找命令看模块名就够了。

mod inspect;
mod install;
mod launch;
mod list;
mod login;
mod opts;
mod repair;
mod verify;
mod versions;

use list::cmd_list;
use inspect::cmd_inspect;
use launch::cmd_launch;
use verify::cmd_verify;
use repair::cmd_repair;
use versions::cmd_versions;
use install::cmd_install;
use login::cmd_login;

#[cfg(test)]
use login::resolve_account;
#[cfg(test)]
use opts::{java_mismatch, required_value, Args, JavaMismatch};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = run(&args);
    std::process::exit(code);
}

fn run(args: &[String]) -> i32 {
    if args.is_empty() {
        print_usage();
        return 2;
    }

    match args[0].as_str() {
        "list" => cmd_list(&args[1..]),
        "inspect" => cmd_inspect(&args[1..]),
        "launch" => cmd_launch(&args[1..]),
        "verify" => cmd_verify(&args[1..]),
        "repair" => cmd_repair(&args[1..]),
        "versions" => cmd_versions(&args[1..]),
        "install" => cmd_install(&args[1..]),
        "login" => cmd_login(&args[1..]),
        "help" | "-h" | "--help" => {
            print_usage();
            0
        }
        "-V" | "--version" => {
            println!("AICraft Launcher {}", aicraft_core::VERSION);
            0
        }
        other => {
            eprintln!("未知子命令: {}", other);
            print_usage();
            2
        }
    }
}

fn print_usage() {
    println!(
        "AICraft Launcher {} —— MCJE 启动器核心\n\
         \n\
         用法:\n\
         \x20 aicraft list     <game_dir>                列出已安装版本\n\
         \x20 aicraft versions [--snapshots] [--limit N]  列出可安装的官方版本\n\
         \x20 aicraft install  <game_dir> <version> [选项]  安装某个版本\n\
         \x20 aicraft inspect  <game_dir> <version>       打印启动参数（不启动）\n\
         \x20 aicraft launch   <game_dir> <version> [选项]  启动游戏\n\
         \x20 aicraft verify   <game_dir> <version>       校验资源与库完整性\n\
         \x20 aicraft repair   <game_dir> <version>       校验并补全缺失文件\n\
         \n\
         install 选项:\n\
         \x20 --name <实例名>       装成指定名字的实例（同一版本可装多份）\n\
         \x20 --dry-run            只显示计划，不下载\n\
         \x20 --jobs <N>           并发下载数（默认 8）\n\
         \n\
         launch 选项:\n\
         \x20 --username <名字>    用这个名字离线进入（不加则用账号文件里的账号）\n\
         \x20 --java <路径>        指定 java 可执行文件\n\
         \x20 --xmx <MB>           最大内存（默认 4096）\n\
         \x20 --isolate           强制实例隔离（游戏目录 = versions/<id>）\n\
         \x20 --no-isolate        强制共享目录（游戏目录 = .minecraft）\n\
         \x20 --dry-run            只打印命令，不真正启动\n\
         \x20 --show-cmd           打印完整命令行\n\
         \x20 --allow-java-mismatch  Java 版本与要求不符时仍然启动\n\
         \n\
         verify 选项:\n\
         \x20 --hash               连 SHA-1 一并校验（慢，但能发现内容损坏）\n\
         \n\
         repair 选项:\n\
         \x20 --dry-run            只列出要下载什么，不实际下载\n\
         \x20 --jobs <N>           并发下载数（默认 6）",
        aicraft_core::VERSION
    );
    println!(
        "\n\
         login 选项:\n\
         \x20 --browser            用浏览器授权码登录（默认走设备码）\n\
         \x20 --store <路径>         账号文件位置（默认 <数据目录>\\accounts.json）"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn an_option_takes_the_value_after_it() {
        let args = argv(&["--username", "Steve"]);
        assert_eq!(required_value(&args, 1, "--username").ok(), Some("Steve"));
    }

    #[test]
    fn a_missing_value_is_an_error_not_a_default() {
        let args = argv(&["--username"]);
        assert_eq!(required_value(&args, 1, "--username").unwrap_err(), 2);
    }

    #[test]
    fn another_option_is_not_mistaken_for_a_value() {
        // `--java --dry-run` 曾会被读成「Java 的路径叫 --dry-run」。
        let args = argv(&["--java", "--dry-run"]);
        assert_eq!(required_value(&args, 1, "--java").unwrap_err(), 2);
    }

    #[test]
    fn the_cursor_steps_over_the_value_it_took() {
        // 取完值之后，下一轮必须落在**值后面那一项**上。少走这一步的话，
        // 值会被当成位置参数再吃一遍 —— 多循环一次不会崩，只会悄悄出错。
        let args = argv(&["--jobs", "4", "game", "1.20.1"]);
        let mut cursor = Args::new(&args);
        let mut seen: Vec<String> = Vec::new();
        while let Some(arg) = cursor.peek() {
            match arg {
                "--jobs" => {
                    seen.push(format!("jobs={}", cursor.positive("--jobs").unwrap()));
                }
                other => seen.push(format!("pos={}", other)),
            }
            cursor.advance();
        }
        assert_eq!(seen, vec!["jobs=4", "pos=game", "pos=1.20.1"]);
    }

    #[test]
    fn a_bad_number_names_the_flag_that_was_wrong() {
        let args = argv(&["--jobs", "0"]);
        let mut cursor = Args::new(&args);
        assert_eq!(cursor.positive("--jobs").unwrap_err(), 2);

        let args = argv(&["--xmx", "128"]);
        let mut cursor = Args::new(&args);
        assert_eq!(cursor.clamped("--xmx", 512, 65536, "（MB）").unwrap_err(), 2);

        let args = argv(&["--xmx", "8192"]);
        let mut cursor = Args::new(&args);
        assert_eq!(cursor.clamped("--xmx", 512, 65536, "（MB）").ok(), Some(8192));
    }

    #[test]
    fn a_flag_at_the_end_is_not_a_value() {
        let args = argv(&["--store"]);
        let mut cursor = Args::new(&args);
        assert_eq!(cursor.value("--store").unwrap_err(), 2);
    }
    #[test]
    fn a_matching_java_is_accepted_silently() {
        assert_eq!(java_mismatch(21, 21, false), JavaMismatch::Fine);
        assert_eq!(java_mismatch(21, 21, true), JavaMismatch::Fine);
    }

    #[test]
    fn an_older_java_is_refused_unless_the_player_insists() {
        assert_eq!(java_mismatch(21, 8, false), JavaMismatch::Refused);
        assert_eq!(java_mismatch(21, 8, true), JavaMismatch::ForcedOn);
    }

    #[test]
    fn an_explicit_username_wins_over_the_saved_account() {
        // 这条路径必须在读账号文件**之前**就返回：玩家点名要离线进场，
        // 就不该被存着的正版账号顶掉，也不该为了知道这个去碰磁盘。
        let (account, note) = resolve_account(Some("Alex"));
        assert_eq!(account.username, "Alex");
        assert!(note.is_none());
    }

    #[test]
    fn a_newer_java_is_a_mismatch_too() {
        // 21 跑 17 的目标字节码通常没事，但模组未必；界面对这一档也会问一句。
        assert_eq!(java_mismatch(17, 21, false), JavaMismatch::Refused);
        assert_eq!(java_mismatch(17, 21, true), JavaMismatch::ForcedOn);
    }
}
