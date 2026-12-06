//! `login`：正版登录，以及启动前决定用哪个账号。

use std::path::PathBuf;

use aicraft_core::launch::Account;

use crate::opts::Args;

/// 取这次构建带的客户端 ID；没带就把原因原样交回去。
///
/// 从前这里失败后返回空串继续走：空 ID 只会换来一个含糊的 400，
/// 玩家看到的是「续期失败」，排查方向全错。现在由调用方决定怎么降级。
pub(crate) fn configured_client_id() -> Result<&'static str, String> {
    match aicraft_core::auth::client_id() {
        Ok(id) => Ok(id),
        Err(e) => {
            eprintln!("{}", e);
            print_auth_error(&e);
            Err("这一份构建没有带 Azure 应用 ID，没法续期正版会话".to_string())
        }
    }
}

/// 正版登录：默认设备码（终端里最省事），`--browser` 走浏览器回调。
///
/// 客户端 ID 由编译期注入（`build.rs`），源码里不带。
pub(crate) fn cmd_login(args: &[String]) -> i32 {
    use aicraft_core::auth::{self, msa, store};

    let client_id = aicraft_core::auth::client_id();
    let client_id: &str = match client_id {
        Ok(id) => id,
        Err(e) => {
            eprintln!("{}", e);
            print_auth_error(&e);
            return 1;
        }
    };
    let mut browser = false;
    let mut store_path = store::default_path();

    let mut cursor = Args::new(args);
    while let Some(arg) = cursor.peek() {
        match arg {
            "--browser" => browser = true,
            // 少写路径时从前会悄悄用默认位置登录，账号就存到别处去了。
            "--store" => match cursor.value("--store") {
                Ok(p) => store_path = PathBuf::from(p),
                Err(code) => return code,
            },
            other => {
                eprintln!("未知选项: {}", other);
                return 2;
            }
        }
        cursor.advance();
    }

    if !aicraft_core::transport::curl_available() {
        eprintln!("找不到可用的 curl，无法联网。");
        return 1;
    }

    let http = auth::CurlHttp;

    let tokens = if browser {
        let login = match msa::BrowserLogin::start(client_id) {
            Ok(login) => login,
            Err(e) => {
                eprintln!("{}", e);
                return 1;
            }
        };
        println!("请在浏览器里完成登录：");
        println!("  {}", login.url());
        if let Err(e) = msa::open_browser(login.url()) {
            println!("（自动打开失败：{}，请手动复制上面的链接）", e);
        }
        match login.wait(&http, client_id, std::time::Duration::from_secs(300)) {
            Ok(tokens) => tokens,
            Err(e) => {
                print_auth_error(&e);
                return 1;
            }
        }
    } else {
        let code = match msa::request_device_code(&http, client_id) {
            Ok(code) => code,
            Err(e) => {
                print_auth_error(&e);
                return 1;
            }
        };
        println!("1. 打开 {}", code.verification_uri);
        println!("2. 输入代码 {}", code.user_code);
        if !code.message.is_empty() {
            println!("   {}", code.message);
        }
        println!("等待你在浏览器里完成授权……（{} 秒内有效）", code.expires_in);
        match msa::wait_for_device_code(&http, client_id, &code) {
            Ok(tokens) => tokens,
            Err(e) => {
                print_auth_error(&e);
                return 1;
            }
        }
    };

    let account = match auth::complete_login(&http, &tokens) {
        Ok(account) => account,
        Err(e) => {
            print_auth_error(&e);
            return 1;
        }
    };

    println!("登录成功：{}（{}）", account.username, account.uuid);

    // 带锁写：界面那个启动器可能正开着，别把它的改动盖掉。
    match store::update(&store_path, |accounts| {
        accounts.upsert(store::StoredAccount::from_login(&account, &tokens));
        Ok(())
    }) {
        Ok(_) => println!("账号已保存到 {}", store_path.display()),
        Err(e) => {
            eprintln!("保存账号失败：{}", e);
            return 1;
        }
    }

    0
}

/// 启动前决定用哪个账号。
///
/// `wanted` 是 `--username` 给的名字：给了就照给，不再拿账号文件顶替。
/// 从前这个参数只是个「没账号时用的默认名」——玩家明确写了 `--username Steve`
/// 却发现进服的是自己存着的正版账号，选项被悄悄盖掉了，这比报错更难懂。
///
/// 顺序：`--username` → 账号文件里最近用过的正版账号 → 过期就续期 →
/// 续不了再退回离线（并说明原因）。宁可明确降级，也不要拿过期令牌进服：
/// 那会在服务端报一句和本启动器毫无关系的「验证失败」，更难排查。
pub(crate) fn resolve_account(wanted: Option<&str>) -> (Account, Option<String>) {
    use aicraft_core::auth::{self, store};

    // 玩家点名要的名字优先。账号文件里存着什么是他的事，不替他做主。
    if let Some(name) = wanted {
        return (Account::offline(name), None);
    }

    let path = store::default_path();
    let saved = store::AccountStore::load_or_default(&path);
    let Some(stored) = saved.accounts.first().cloned() else {
        return (Account::offline("Steve"), None);
    };

    // 提前一点续：等到「已经过期」才动手，装着装着就过期了。
    if !stored.needs_renewal(store::now_unix()) {
        return (stored.to_account(), None);
    }

    // 续期要客户端 ID；这份构建没带就别往下走 —— 空串只会换来一个含糊的 400，
    // 玩家看到的是「续期失败」，排查方向全错。
    let client_id = match configured_client_id() {
        Ok(id) => id,
        Err(message) => {
            return (
                Account::offline(&stored.name),
                Some(format!(
                    "{}；这次只能该账号离线进服，请重新登录一次",
                    message
                )),
            );
        }
    };

    if !aicraft_core::transport::curl_available() {
        return (
            Account::offline(&stored.name),
            Some("找不到可用的 curl，无法续期正版会话；本次用离线模式".to_string()),
        );
    }

    // 拿锁、换令牌、存盘一次做完；界面那边同时按刷新也不会互相盖。
    // 启动前校准：不是「用户点名要刷新」，所以不该的续期一次都不做。
    match store::renew_in_place(&path, &stored.uuid, &auth::CurlHttp, client_id, false, |_| {}) {
        Ok(stored) => {
            let account = stored.to_account();
            (
                account,
                Some(format!("正版会话快要过期，已提前续期（{}）", stored.name)),
            )
        }
        Err(store::RenewError::Store(e)) => (
            Account::offline(&stored.name),
            Some(format!("自动续期失败：{}；本次用离线模式", e)),
        ),
        Err(store::RenewError::Auth(e)) => (
            Account::offline(&stored.name),
            Some(format!("自动续期失败：{}；本次用离线模式", e)),
        ),
    }
}

/// 打印登录错误；对常见错误补一句「接下来该做什么」。
pub(crate) fn print_auth_error(error: &aicraft_core::auth::AuthError) {
    use aicraft_core::auth::AuthErrorKind;

    eprintln!("登录失败：{}", error);
    match error.kind {
        AuthErrorKind::ClientNotPublic => {
            eprintln!("去 Azure 应用 → 身份验证，勾上「允许公共客户端流」。");
        }
        AuthErrorKind::NoXboxProfile => {
            eprintln!("先打开 https://www.xbox.com 登录一次，把 Xbox 档案建出来。");
        }
        AuthErrorKind::NoXboxRegion => {
            eprintln!("这需要把微软账号的地区改到支持 Xbox Live 的地方。");
        }
        AuthErrorKind::ChildAccount => {
            eprintln!("让家长在 https://account.microsoft.com/family 里同意。");
        }
        AuthErrorKind::NotEntitled => {
            eprintln!(
                "这个微软账号名下没有 Java 版：没在 minecraft.net 买过，Game Pass 也可能已经过期。"
            );
        }
        AuthErrorKind::GamePassNotActive => {
            eprintln!("Game Pass 已经在账号上了，但 Java 版的授权还没落下来。");
            eprintln!("确认订阅里勾了 Java 版；领完之后可能要等几分钟。");
            eprintln!("想看官方怎么判定：https://www.minecraft.net/havejava");
        }
        AuthErrorKind::ProfileMissing => {
            eprintln!("这个账号有 Java 版，只是还没建过游戏档案。");
            eprintln!("去 minecraft.net 或官方启动器登录一次，设个名字就好。");
        }
        AuthErrorKind::AppNotApproved => {
            eprintln!("微软账号、Xbox Live、XSTS 都已经通过了，卡在 Minecraft 服务这一跳。");
            eprintln!("这是 Mojang 对第三方启动器的白名单：新注册的 Azure 应用会被拒绝，");
            eprintln!("只能等审批（https://aka.ms/AppRegInfo）。审批通过前请用离线模式。");
        }
        AuthErrorKind::MissingClientId => {
            eprintln!("这一份构建没有带 Azure 应用 ID，正版登录用不了。");
            eprintln!("编译时设 AICRAFT_CLIENT_ID，或在仓库根放一个 .client-id 文件。");
        }
        AuthErrorKind::Network => {
            eprintln!("检查网络；这个启动器走系统 curl，代理设置也要跟着设。");
        }
        _ => {}
    }
    if !error.body.is_empty() {
        let snippet: String = error.body.chars().take(500).collect();
        eprintln!("服务端原始响应: {}", snippet.trim());
    }
}
