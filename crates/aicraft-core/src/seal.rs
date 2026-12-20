//! 把登录凭证封在本机：换台电脑就解不开。
//!
//! 玩家的诉求是「这份令牌只在这台机器上有效」。做法是两层：
//!
//! 1. **随机种子**：第一次写账号文件时生成 32 字节，存在数据目录里。
//! 2. **机器指纹**：`MachineGuid` + 计算机名 + 用户目录，运行时现取。
//!
//! 密钥 = `SHA256(种子 ‖ 指纹)`；正文用它的密钥流异或，密钥流里还掺了每次
//! 新取的 16 字节 nonce；校验标签是 `HMAC-SHA256(钥匙, nonce ‖ 明文)`，不带
//! 钥匙算不出来。把 `accounts.json` 拷到另一台电脑，指纹不同 → 密钥不同 →
//! 标签对不上 → 当作「这份凭证不是这台机器的」，玩家重新登录即可。
//!
//! 不假装这是加密：这层防线挡的是「把文件夹复制走」，挡不住愿意改二进制的
//! 人。真要防那个，得用 TPM 或 DPAPI，而我们连一个外部 crate 都不引，
//! 也没法在 `unsafe_code = "forbid"` 下调 Win32。这一点在文档里说清楚，
//! 比写一句「已加密」更诚实。

use crate::hex::to_hex;
use crate::sha256;

/// 种子文件名（放在数据目录里，和 `accounts.json` 同一个文件夹）。
pub const SEED_FILE: &str = "machine.key";

/// 当前包裹格式。
///
/// 第 1 版的毛病有两个：密钥流只由钥匙决定（同一把钥匙、同一段明文永远
/// 得到同一段密文，能看得出「两份文件内容一样」），校验位是 `SHA256(明文)`
/// 的前 8 字节 —— 不带钥匙，改过的正文能自己配一个新校验位。
///
/// 第 2 版加了 16 字节随机 nonce（进密钥流），并把校验位换成
/// `HMAC-SHA256(钥匙, nonce ‖ 明文)`。旧文件仍然能读（见 [`LEGACY_HEADER`]）。
const HEADER: &str = "aicraft-seal-2";

/// 第 1 版的标记：只读不写，读到就按老规矩解一次，下次保存自动升级。
const LEGACY_HEADER: &str = "aicraft-seal-1";

/// 同一个标记的公开副本：测试与排查时拿来判断「这文件封过没有」。
pub const SEAL_MARKER: &str = HEADER;

/// 机器指纹：换机器（或换 Windows 用户）就会变的那些东西。
///
/// 结果缓存：每次调用都要跑一次 `reg query`，而账号文件一改就要取密钥。
///
/// 取不到 `MachineGuid` 就报错，**不拿空串顶上**。空串会算出一把「残钥」：
/// 用它封过的文件，等下次 `reg` 恢复正常、指纹完整了，就再也解不开了。
/// 缓存只存成功的那一份，失败的下次调用还会重试。
pub fn machine_hint() -> Result<&'static str, String> {
    machine_hints()?
        .first()
        .map(String::as_str)
        .ok_or_else(|| "机器指纹缓存状态异常".to_string())
}

/// 机器指纹的候选写法，**新的在前**。
///
/// 封新文件只用第一个（规范写法）；解旧文件要挨个试。
///
/// 为什么要候选：`USERPROFILE` 是环境变量，同一台机器上不同启动方式
/// （双击、从别的程序里拉起、8.3 短名字的路径）拿到的写法可能不一样 ——
/// 大小写、末尾反斜杠、`C:\Users\ADMINI~1` 这种短名。早期版本按原样
/// 拼进指纹，于是换个写法启动就「不是这台电脑」了。
///
/// 修的办法不是「改成规范写法就完事」—— 那会让已经存过账号的人当场被锁在
/// 门外。所以把历史写法也留在列表里：新文件按规范写，旧文件仍能被认出来。
/// 8.3 短名没法从长名反推，这里覆盖不到，只能靠「换一种写法启动」被记下。
pub fn machine_hints() -> Result<&'static [String], String> {
    use std::sync::OnceLock;
    static CACHED: OnceLock<Vec<String>> = OnceLock::new();
    if let Some(cached) = CACHED.get() {
        return Ok(cached.as_slice());
    }
    let guid = registry_machine_guid().ok_or_else(|| {
        "无法读取本机的 MachineGuid（注册表查询失败），当前无法给账号文件上锁。".to_string()
    })?;
    let computer = std::env::var("COMPUTERNAME").ok();
    let user = std::env::var("USERPROFILE").ok();
    let raw = fingerprint(&guid, computer.as_deref(), user.as_deref())?;
    let normalized = normalized_hint(&raw);
    let mut list = vec![normalized];
    if list[0] != raw {
        // 历史写法：当年就是照原样拼的，用它算出的钥匙才能解开旧文件。
        list.push(raw);
    }
    let _ = CACHED.set(list);
    CACHED
        .get()
        .map(|list| list.as_slice())
        .ok_or_else(|| "机器指纹缓存状态异常".to_string())
}

/// 把指纹规整成规范写法：全小写、去掉每一段末尾的路径分隔符。
///
/// 只动「写法」，不动「内容」—— 三段还是那三段，同一台机器的两种写法
/// 规整之后必须落到同一个串上，这条由测试钉住。
fn normalized_hint(hint: &str) -> String {
    hint.split('|')
        .map(|part| part.trim().trim_end_matches(['\\', '/']).to_lowercase())
        .collect::<Vec<_>>()
        .join("|")
}

/// 机器指纹 = `MachineGuid|计算机名|用户目录`。
///
/// 三项一个都不能缺。缺了拿空串顶上，算出来的是一把「残钥」：用它封过的
/// 文件，等环境恢复正常、指纹完整了，就再也解不开 —— 和 `MachineGuid`
/// 取不到是同一类事故，所以一样报错。计划任务、服务、被清空环境的父进程
/// 起启动器时会踩到这个。
fn fingerprint(guid: &str, computer: Option<&str>, user: Option<&str>) -> Result<String, String> {
    let mut parts: Vec<&str> = Vec::with_capacity(3);
    parts.push(guid);
    for (name, value) in [("COMPUTERNAME", computer), ("USERPROFILE", user)] {
        match value.map(str::trim).filter(|text| !text.is_empty()) {
            Some(value) => parts.push(value),
            None => {
                return Err(format!(
                    "无法读取本机的 {}（环境变量为空），当前无法给账号文件上锁。",
                    name
                ));
            }
        }
    }
    Ok(parts.join("|"))
}

/// 从注册表取 `MachineGuid`。
///
/// 不用 winreg：那要引依赖，而出问题的机器上恰恰是拉不到依赖的那种。
/// `reg.exe` 到处都有，输出也稳定。用绝对路径起它 —— 裸名字会被当前目录里
/// 的同名 exe 抢走（见 [`crate::sysbin`]）。
fn registry_machine_guid() -> Option<String> {
    let output = crate::spawn::silent(crate::sysbin::system32_exe("reg"))
        .args([
            "query",
            r"HKLM\SOFTWARE\Microsoft\Cryptography",
            "/v",
            "MachineGuid",
            // 显式指定 64 位视图：从 32 位进程里跑默认会被重定向到
            // WOW6432Node，那一支下面根本没有 MachineGuid。
            "/reg:64",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        if !line.contains("MachineGuid") {
            continue;
        }
        // 形如 `    MachineGuid    REG_SZ    xxxx-xxxx-...`
        if let Some(value) = line.split_whitespace().last() {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// 读出数据目录里的种子；**只读，不生成**。
///
/// 解开既有的账号文件时走这条：种子没了就该报「缺少 machine.key」。
/// 顺手生成一把新钥匙是最坏的处理 —— 它解不开旧文件，还会把「种子丢了」
/// 伪装成「文件坏了」，让人往错的方向找。
pub fn load_seed(dir: &std::path::Path) -> Result<[u8; 32], String> {
    let path = dir.join(SEED_FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            if let Some(seed) = decode_seed(text.trim()) {
                return Ok(seed);
            }
            // 文件在、内容还不完整：可能另一个实例刚 `create_new` 出来、
            // 一个字节都还没写。等它几眼再判死 —— 否则首启撞车会被误报成
            // 「种子损坏」，还白白备份一份残缺文件。
            read_ready_seed(&path)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(format!(
            "缺少 {}。它是解开账号文件的唯一一把钥匙，没有它算出来的密钥对不上；\
             从备份里找回这个文件再打开启动器。",
            path.display()
        )),
        Err(e) => Err(format!("读取 {} 失败：{}", path.display(), e)),
    }
}

/// 读出数据目录里的种子；没有就生成一份。
///
/// 种子本身不是秘密（和账号文件放在一起），它的作用是让两台装了同一份
/// 启动器的机器即使指纹撞了也对不上密钥，同时避免「所有用户共用一个密钥」。
pub fn load_or_create_seed(dir: &std::path::Path) -> Result<[u8; 32], String> {
    let path = dir.join(SEED_FILE);
    // 已经有种子就只读：损坏的种子必须原样报错，不能被「重新生成」盖掉。
    if path.is_file() {
        return load_seed(dir);
    }

    let raw = crate::auth::random_bytes(32);
    let mut seed = [0u8; 32];
    seed.copy_from_slice(&raw);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("创建目录 {} 失败：{}", parent.display(), e))?;
    }
    // `create_new` 而不是 `write`：两个实例同时首启时，抢输的那个不会把
    // 赢家写好的种子覆盖掉，而是回头去读它那一份。
    let opened = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path);
    match opened {
        Ok(mut file) => {
            use std::io::Write;
            // 写失败就把这个半截文件删掉。留着的话下次启动会读到一段不完整
            // 的十六进制、被判成「种子损坏」——磁盘满一次就把玩家永久卡在
            // 门外，而他手里其实什么都没有。
            let written = file
                .write_all(to_hex(&seed).as_bytes())
                .and_then(|()| file.sync_all());
            if let Err(e) = written {
                drop(file);
                let _ = std::fs::remove_file(&path);
                return Err(format!("写入 {} 失败：{}", path.display(), e));
            }
            Ok(seed)
        }
        // 另一个实例刚抢到这个名字：它可能还没写完，等它几眼再读。
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => read_ready_seed(&path),
        Err(e) => Err(format!("写入 {} 失败：{}", path.display(), e)),
    }
}

/// 等对面把种子写完再读。
///
/// 抢输的那个实例进到这里时，赢家可能刚 `create_new` 出来、一个字节都还没写。
/// 读到空的或半截的就隔 20 ms 再看，最多 5 次；5 次都读不全才按「真的坏了」
/// 处理 —— 那种情况才备份，不能让一次正常的首启撞车留下个 `.key.broken-*`。
fn read_ready_seed(path: &std::path::Path) -> Result<[u8; 32], String> {
    // 等的是「另一个实例把 64 个字符写完」，不是几个毫秒的间隙。
    //
    // 从前是 5 次 × 20 ms = 100 ms：赢家 `create_new` 之后还要 `write_all`
    // 加 `sync_all`，机械盘或者杀软正在扫的时候，一次同步就能超过 100 ms。
    // 输的那个于是把一份正在写的种子判成「损坏」，还给它留了个备份。
    // 一秒半足够覆盖慢盘，又不至于让真的坏种子把启动拖成几秒。
    const WAIT: std::time::Duration = std::time::Duration::from_millis(1500);
    const GAP: std::time::Duration = std::time::Duration::from_millis(20);

    let deadline = std::time::Instant::now() + WAIT;
    loop {
        let last = std::time::Instant::now() >= deadline;
        match std::fs::read_to_string(path) {
            Ok(text) => {
                if let Some(seed) = decode_seed(text.trim()) {
                    return Ok(seed);
                }
                if last {
                    break;
                }
                std::thread::sleep(GAP);
            }
            // 文件还没被创建出来（赢家刚删掉要重写之类），同样再等等。
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if last {
                    break;
                }
                std::thread::sleep(GAP);
            }
            Err(e) => return Err(format!("读取 {} 失败：{}", path.display(), e)),
        }
    }
    Err(broken_seed(path))
}

/// 种子文件坏了：先原样留一份副本，再报错。
///
/// 绝「删掉重生成」：种子是解开既有账号文件的唯一一把钥匙，覆盖它等于把
/// 玩家的账号永久锁死。留个副本，至少还有人工抢救的余地。
fn broken_seed(path: &std::path::Path) -> String {
    let saved = backup_broken_seed(path);
    format!(
        "{} 已损坏（内容不是 64 位十六进制）。为避免账号文件被永久锁死，此处停止写入。{}可手动将其改回原内容，或从备份恢复。",
        path.display(),
        saved
    )
}

/// 把坏掉的种子原样留一份副本，返回一句给人看的话。
fn backup_broken_seed(path: &std::path::Path) -> String {
    // 种子一直坏着的话，每次启动都会再备份一份，文件名还带时间戳，几天就堆
    // 成一堆一模一样的副本。已经有内容相同的备份就认它，不再复制。
    match existing_backup(path) {
        Some(backup) => format!("已存在内容相同的备份：{}。", backup.display()),
        None => {
            let backup =
                path.with_extension(format!("key.broken-{}", crate::auth::store::now_unix()));
            match std::fs::copy(path, &backup) {
                Ok(_) => format!("损坏的原文件已备份至 {}。", backup.display()),
                Err(e) => format!("备份至 {} 未能成功：{}。", backup.display(), e),
            }
        }
    }
}

/// 同目录里已经有一份和它内容相同的备份了吗？
///
/// 只认 `<种子文件名>.broken-*`：种子和备份放在一起，玩家要抢救的时候
/// 一眼就能找齐。
/// 把一份坏掉的种子备份走、再换一把新的。
///
/// 只该在「这把种子什么也没锁着」的时候调用 —— 也就是旁边还没有账号文件。
/// 有账号文件时换种子等于换钥匙，那些文件就再也打不开了，所以调用方要先确认。
pub fn replace_broken_seed(dir: &std::path::Path) -> Result<[u8; 32], String> {
    let path = dir.join(SEED_FILE);
    let note = backup_broken_seed(&path);
    std::fs::remove_file(&path).map_err(|e| format!("删除 {} 失败：{}", path.display(), e))?;
    crate::logging::warn(format!("{} 重新生成了一把种子（{}）", path.display(), note));
    // 不能直接 `create_seed`（那是一条 `fs::write`）：从上面删掉到写完之间，
    // 另一个进程完全可能用 `create_new` 抢先建了自己的种子、并且已经拿它封好
    // 账号文件 —— 这里再一盖，那份账号就永久解不开了。
    //
    // `load_or_create_seed` 走的是 `create_new` + 抢输就回头读，正好把这个
    // 窗口堵上：它要么建出新种子，要么老老实实采用别人已经建好的那一把。
    load_or_create_seed(dir)
}

fn existing_backup(path: &std::path::Path) -> Option<std::path::PathBuf> {
    let current = std::fs::read(path).ok()?;
    let dir = path.parent()?;
    let prefix = format!("{}.broken-", path.file_name()?.to_string_lossy());
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        if !entry.file_name().to_string_lossy().starts_with(&prefix) {
            continue;
        }
        if std::fs::read(entry.path())
            .map(|bytes| bytes == current)
            .unwrap_or(false)
        {
            return Some(entry.path());
        }
    }
    None
}

fn decode_seed(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 {
        return None;
    }
    let bytes = from_hex(text)?;
    if bytes.len() != 32 {
        return None;
    }
    let mut seed = [0u8; 32];
    seed.copy_from_slice(&bytes);
    Some(seed)
}

/// 由种子和机器指纹算出实际使用的密钥。
pub fn derive_key(seed: &[u8; 32], hint: &str) -> [u8; 32] {
    let mut hasher = sha256::Sha256Stream::new();
    hasher.update(seed);
    hasher.update(b"|aicraft-seal|");
    hasher.update(hint.as_bytes());
    hasher.finish()
}

/// 封起来：返回带标记的 JSON，可以直接当文件内容写。
///
/// 每次调用都取一个新的 nonce，所以同样的明文封两次，文件内容不同 ——
/// 拿两份账号文件对比密文，看不出它们写的是一模一样的东西。
pub fn seal(plain: &str, key: &[u8; 32]) -> String {
    let nonce = crate::auth::random_bytes(NONCE_LEN);
    let data = xor_keystream(plain.as_bytes(), &stream_key(key, &nonce));
    // 校验标签：HMAC 要钥匙才算得出来，改过正文就配不上
    let tag = tag_for(key, &nonce, plain.as_bytes());
    format!(
        r#"{{"format":"{}","nonce":"{}","tag":"{}","data":"{}"}}"#,
        HEADER,
        to_hex(&nonce),
        to_hex(&tag),
        to_hex(&data)
    )
}

/// 解开；对不上（换了机器、文件被改过）返回错误。
///
/// 两代格式都认：当前是带 nonce 与 HMAC 的第 2 版，第 1 版按老规矩解一次。
/// 读旧文件不会失败，随便保存一次就自动升级成第 2 版。
pub fn unseal(text: &str, key: &[u8; 32]) -> Result<String, String> {
    let value = crate::json::parse(text).map_err(|e| format!("登录凭证数据已损坏：{}", e))?;
    let format = value
        .get("format")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    match format {
        HEADER => unseal_current(&value, key),
        LEGACY_HEADER => unseal_legacy(&value, key),
        other => Err(format!("无法识别的登录凭证格式：{}", other)),
    }
}

/// 第 2 版：nonce 参与密钥流，标签是 HMAC。
fn unseal_current(value: &crate::json::Json, key: &[u8; 32]) -> Result<String, String> {
    let nonce = field(value, "nonce")?;
    let tag = field(value, "tag")?;
    let data = field(value, "data")?;

    let nonce = from_hex(nonce).ok_or_else(|| "nonce 不是合法的十六进制".to_string())?;
    // 空的或长度不对的 nonce 也会一路走完流程：密钥流照算、标签照样能配上，
    // 只是那 16 字节的随机性没了。长度不对就直接判死，别装作读懂了。
    if nonce.len() != NONCE_LEN {
        return Err(format!(
            "登录凭证的 nonce 长度不对（当前 {} 字节，应为 {} 字节）",
            nonce.len(),
            NONCE_LEN
        ));
    }
    let bytes = from_hex(data).ok_or_else(|| "登录凭证正文不是十六进制".to_string())?;
    let expected = from_hex(tag).ok_or_else(|| "校验标签不是合法的十六进制".to_string())?;

    let plain = xor_keystream(&bytes, &stream_key(key, &nonce));
    // 先验标签再交还明文：对不上时这段字节什么也不能证明
    if !same_tag(&expected, &tag_for(key, &nonce, &plain)) {
        return Err("这份登录凭证不是这台电脑上的，无法解开".to_string());
    }
    String::from_utf8(plain).map_err(|_| "解密后的内容不是文本".to_string())
}

/// 第 1 版：老文件，只读。
///
/// 它没有 nonce，校验位也不带钥匙 —— 这两点正是要换掉它的原因。留着这段
/// 只为不让已经存过账号的玩家被迫重新登录一遍。
fn unseal_legacy(value: &crate::json::Json, key: &[u8; 32]) -> Result<String, String> {
    let check = field(value, "check")?;
    let data = field(value, "data")?;
    let bytes = from_hex(data).ok_or_else(|| "登录凭证正文不是十六进制".to_string())?;
    let plain = xor_keystream(&bytes, key);
    let expected = from_hex(check).ok_or_else(|| "校验位不是合法的十六进制".to_string())?;
    let actual = &sha256::sha256(&plain)[..8];
    if !same_tag(&expected, actual) {
        return Err("这份登录凭证不是这台电脑上的，无法解开".to_string());
    }
    String::from_utf8(plain).map_err(|_| "解密后的内容不是文本".to_string())
}

/// 取一个字符串字段；缺了就报清楚缺哪个。
fn field<'a>(value: &'a crate::json::Json, name: &str) -> Result<&'a str, String> {
    value
        .get(name)
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("登录凭证缺少{}", field_label(name)))
}

fn field_label(name: &str) -> &'static str {
    match name {
        "nonce" => " nonce",
        "tag" => "校验标签",
        "data" => "正文",
        "check" => "校验位",
        _ => "字段",
    }
}

/// 判断一段文件内容是不是老版本的明文账号文件。
///
/// 两代的标记都要认：只认当前这一版的话，第 1 版的文件会被当成明文去解析，
/// 玩家那边就成了「账号全没了」。
pub fn looks_plain(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.starts_with('{') && !trimmed.contains(HEADER) && !trimmed.contains(LEGACY_HEADER)
}

/// nonce 长度：16 字节足够让同一把钥匙下的两段密文不重样。
const NONCE_LEN: usize = 16;

/// 第 2 版真正拿去产生密钥流的那把钥匙 = SHA256(钥匙 ‖ nonce)。
///
/// 第 1 版直接拿钥匙喂密钥流，于是「同一把钥匙 + 同一段明文」永远得到同一段
/// 密文：手里有两份账号文件的人，一眼就能看出它们写的是同一份东西。
fn stream_key(key: &[u8; 32], nonce: &[u8]) -> [u8; 32] {
    let mut hasher = sha256::Sha256Stream::new();
    hasher.update(key);
    hasher.update(b"|aicraft-seal-2|nonce|");
    hasher.update(nonce);
    hasher.finish()
}

/// 校验标签 = HMAC-SHA256(钥匙, nonce ‖ 明文)。
fn tag_for(key: &[u8; 32], nonce: &[u8], plain: &[u8]) -> Vec<u8> {
    let mut message = Vec::with_capacity(nonce.len() + plain.len());
    message.extend_from_slice(nonce);
    message.extend_from_slice(plain);
    crate::sha256::hmac(key, &message).to_vec()
}

fn xor_keystream(data: &[u8], key: &[u8; 32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut counter: u32 = 0;
    while out.len() < data.len() {
        let mut hasher = sha256::Sha256Stream::new();
        hasher.update(key);
        hasher.update(&counter.to_le_bytes());
        let block = hasher.finish();
        counter = counter.wrapping_add(1);
        for byte in block.iter() {
            if out.len() >= data.len() {
                break;
            }
            out.push(*byte);
        }
    }
    for (index, slot) in out.iter_mut().enumerate() {
        *slot ^= data[index];
    }
    out
}

/// 两段标签是不是同一段，**比较时间与内容无关**。
///
/// 普通的 `==` 会在第一个不同的字节上就返回，比较花的时间于是泄露了
/// 「前几个字节猜对了」。这里的标签是本地算出来的、攻击者拿不到密钥，
/// 这条泄露严格来说用不上 —— 但常量时间比较只要几行，没有不写的理由。
fn same_tag(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if bytes.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks(2) {
        let high = hex_digit(pair[0])?;
        let low = hex_digit(pair[1])?;
        out.push((high << 4) | low);
    }
    Some(out)
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> [u8; 32] {
        derive_key(&[7u8; 32], "test-machine")
    }

    #[test]
    fn sealing_round_trips() {
        let plain = r#"{"version":1,"accounts":[]}"#;
        let sealed = seal(plain, &key());
        assert!(sealed.contains(HEADER), "包裹里应当带格式标记：{}", sealed);
        assert!(!sealed.contains("accounts\":[]"), "正文不该是明文");
        assert_eq!(unseal(&sealed, &key()).unwrap(), plain);
    }

    #[test]
    fn the_same_plain_seals_differently_every_time() {
        // 没有 nonce 的时候，两份内容一样的账号文件连密文都一样。
        let plain = "同一段内容";
        let first = seal(plain, &key());
        let second = seal(plain, &key());
        assert_ne!(first, second, "两次封出来的包裹不该一模一样");
        assert_eq!(unseal(&first, &key()).unwrap(), plain);
        assert_eq!(unseal(&second, &key()).unwrap(), plain);
    }

    #[test]
    fn the_tag_is_not_the_plain_hash() {
        // 老的校验位是 SHA256(明文)[..8]：谁都能算，改过的正文能自己配一个。
        let plain = "秘密";
        let sealed = seal(plain, &key());
        let naked = to_hex(&sha256::sha256(plain.as_bytes()));
        assert!(
            !sealed.contains(&naked[..16]),
            "标签不该是明文哈希的前 8 字节：{}",
            sealed
        );
    }

    /// 把 `field` 那一格的第一个十六进制字符换掉，**总长度不变**。
    ///
    /// 不这么写就会踩到一个假通过：在 `nonce` 前面插一个字符只是让十六进制
    /// 变成奇数长度，`from_hex` 当场失败 —— 测试绿着，却没碰过 HMAC 一下。
    fn flip_one_hex(field: &str, sealed: &str) -> String {
        let marker = format!("\"{}\":\"", field);
        let start = sealed.find(&marker).expect("包裹里应当有这个字段") + marker.len();
        let mut chars: Vec<char> = sealed.chars().collect();
        // 换成另一个十六进制字符：'f' → '0'，其余 → 'f'
        chars[start] = if chars[start] == 'f' { '0' } else { 'f' };
        chars.into_iter().collect()
    }

    #[test]
    fn a_swapped_nonce_is_rejected_by_the_tag() {
        let sealed = seal("秘密", &key());
        let flipped = flip_one_hex("nonce", &sealed);
        assert_eq!(flipped.len(), sealed.len(), "这一步只换字符，不该改长度");
        let error = unseal(&flipped, &key()).expect_err("改了 nonce 应当解不开");
        // 报的是「不是这台电脑上的」= 走到了标签比较，而不是半路解析失败
        assert!(error.contains("不是这台电脑上的"), "{}", error);
    }

    #[test]
    fn a_swapped_tag_is_rejected() {
        let sealed = seal("秘密", &key());
        let flipped = flip_one_hex("tag", &sealed);
        assert_eq!(flipped.len(), sealed.len());
        let error = unseal(&flipped, &key()).expect_err("改了标签应当解不开");
        assert!(error.contains("不是这台电脑上的"), "{}", error);
    }

    #[test]
    fn a_swapped_body_byte_is_rejected() {
        // 正文也翻一位：密钥流照解，解出来的明文变了，标签必须拦下来
        let sealed = seal("秘密", &key());
        let flipped = flip_one_hex("data", &sealed);
        assert_eq!(flipped.len(), sealed.len());
        let error = unseal(&flipped, &key()).expect_err("改了正文应当解不开");
        assert!(error.contains("不是这台电脑上的"), "{}", error);
    }

    #[test]
    fn a_seal_1_package_is_still_readable() {
        // 老文件只用老格式封，这里手工拼一份，确认升级之后还能读。
        let plain = "老文件";
        let key = key();
        let data = xor_keystream(plain.as_bytes(), &key);
        let legacy = format!(
            r#"{{"format":"{}","check":"{}","data":"{}"}}"#,
            LEGACY_HEADER,
            to_hex(&sha256::sha256(plain.as_bytes())[..8]),
            to_hex(&data)
        );
        assert_eq!(unseal(&legacy, &key).unwrap(), plain);
        // 而且它不能被当成明文账号文件
        assert!(!looks_plain(&legacy));
    }

    #[test]
    fn another_machine_cannot_open_it() {
        let sealed = seal("秘密", &key());
        let other = derive_key(&[7u8; 32], "another-machine");
        let err = unseal(&sealed, &other).unwrap_err();
        assert!(err.contains("不是这台电脑"), "实际是：{}", err);
    }

    #[test]
    fn a_different_seed_cannot_open_it() {
        let sealed = seal("秘密", &key());
        let other = derive_key(&[8u8; 32], "test-machine");
        assert!(unseal(&sealed, &other).is_err());
    }

    #[test]
    fn tampered_bodies_are_rejected() {
        let sealed = seal("秘密", &key());
        // 改掉正文里一个十六进制字符
        let mut chars: Vec<char> = sealed.chars().collect();
        let position = chars
            .iter()
            .rposition(|c| c.is_ascii_hexdigit())
            .expect("总有十六进制字符");
        let replacement = if chars[position] == 'a' { 'b' } else { 'a' };
        chars[position] = replacement;
        let broken: String = chars.into_iter().collect();
        assert!(unseal(&broken, &key()).is_err());
    }

    #[test]
    fn the_machine_hint_never_comes_back_with_an_empty_guid() {
        // 取不到就报错，绝不返回「|PC|用户目录」这种缺了 MachineGuid 的
        // 残指纹 —— 那样的钥匙会把文件锁死。
        let hint = machine_hint().expect("这台机器上 reg.exe 应当能取到 MachineGuid");
        let guid = hint.split('|').next().unwrap_or_default();
        assert!(
            !guid.is_empty(),
            "机器指纹的第一项必须是 MachineGuid：{}",
            hint
        );
    }

    #[test]
    fn a_broken_seed_file_is_backed_up_not_overwritten() {
        let dir = crate::testutil::fresh_dir("seal-broken-seed");
        let path = dir.join(SEED_FILE);
        std::fs::write(&path, "这不是种子").unwrap();

        let err = load_or_create_seed(&dir).unwrap_err();
        assert!(err.contains("损坏"), "实际是：{}", err);
        // 原文件一个字节都没动：它是解开既有账号文件的唯一一把钥匙
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "这不是种子");
        // 而且留了一份带 broken 的副本
        let backups: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.contains("broken"))
            .collect();
        assert_eq!(backups.len(), 1, "应当留下正好一份备份：{:?}", backups);
    }

    #[test]
    fn creating_the_seed_twice_reuses_the_first_key() {
        let dir = crate::testutil::fresh_dir("seal-seed-once");
        let first = load_or_create_seed(&dir).unwrap();
        let second = load_or_create_seed(&dir).unwrap();
        assert_eq!(first, second, "第二次不该重新生成种子");
    }

    #[test]
    fn plain_legacy_files_are_recognised() {
        assert!(looks_plain(r#"{"version":1,"accounts":[]}"#));
        assert!(!looks_plain(&seal("{}", &key())));
    }

    #[test]
    fn the_fingerprint_refuses_to_leave_a_part_out() {
        // 三项齐了才算指纹
        assert_eq!(
            fingerprint("guid-1", Some("PC"), Some(r"C:\Users\me")).unwrap(),
            r"guid-1|PC|C:\Users\me"
        );
        // 缺计算机名、缺用户目录、或者只给了一片空白，都得报错 ——
        // 拿空串顶上算出来的残钥会把账号文件锁死。
        for (computer, user) in [
            (None, Some(r"C:\Users\me")),
            (Some("PC"), None),
            (Some("  "), Some(r"C:\Users\me")),
            (Some("PC"), Some("")),
        ] {
            let err = fingerprint("guid-1", computer, user).unwrap_err();
            assert!(err.contains("无法给账号文件上锁"), "实际是：{}", err);
        }
    }

    #[test]
    fn two_spellings_of_the_same_path_land_on_one_hint() {
        // 同一台机器换个启动方式，`USERPROFILE` 的大小写和末尾反斜杠可能不同。
        // 规整之后必须落到同一个串上，否则等于换了台电脑，账号全打不开。
        let a = normalized_hint(r"guid|PC|C:\Users\me");
        let b = normalized_hint("GUID|pc|c:\\users\\me\\");
        assert_eq!(a, b, "两种写法应当是同一个指纹");
        // 三段结构不能乱：内容不同就还是不同
        assert_ne!(a, normalized_hint(r"guid|PC|C:\Users\other"));
    }

    #[test]
    fn the_normalised_hint_keeps_every_part() {
        // 规整只管写法，不许把某一段吃空
        let hint = normalized_hint(r"guid-1|PC|C:\Users\me\");
        assert_eq!(hint.split('|').count(), 3, "{}", hint);
        assert!(hint.starts_with("guid-1|pc|"), "{}", hint);
    }

    #[test]
    fn a_nonce_of_the_wrong_length_is_rejected() {
        let key = key();
        let sealed = seal("秘密", &key);
        // 往 nonce 前面塞 4 个十六进制字符：长度变成 18 字节，其余自洽
        let short = sealed.replacen("\"nonce\":\"", "\"nonce\":\"abcd", 1);
        assert_ne!(short, sealed, "得先真的换掉 nonce");
        let err = unseal(&short, &key).unwrap_err();
        assert!(err.contains("nonce 长度不对"), "实际是：{}", err);
    }

    #[test]
    fn a_half_written_seed_is_waited_for_instead_of_buried() {
        // 首启撞车的现场：文件已经被 create_new 出来，字节还没写完。
        // 不能判成「损坏」，更不能留下备份。
        let dir = crate::testutil::fresh_dir("seal-seed-half");
        let path = dir.join(SEED_FILE);
        std::fs::write(&path, "").unwrap();

        let writer = {
            let path = path.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(40));
                std::fs::write(&path, to_hex(&[9u8; 32])).unwrap();
            })
        };
        let seed = load_or_create_seed(&dir).unwrap();
        writer.join().unwrap();
        assert_eq!(seed, [9u8; 32], "该等到对面写完、拿它那一份");

        let backups = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().contains("broken"))
            .count();
        assert_eq!(backups, 0, "正常的首启撞车不该留下备份");
    }

    #[test]
    fn a_seed_that_stays_broken_is_only_backed_up_once() {
        let dir = crate::testutil::fresh_dir("seal-broken-once");
        let path = dir.join(SEED_FILE);
        std::fs::write(&path, "这不是种子").unwrap();

        assert!(load_or_create_seed(&dir).is_err());
        assert!(load_or_create_seed(&dir).is_err());
        assert!(load_or_create_seed(&dir).is_err());

        let backups: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.contains("broken"))
            .collect();
        assert_eq!(backups.len(), 1, "一直坏着也只留一份：{:?}", backups);
    }

    /// 只是读账号的时候，不能顺手把种子生成出来。
    ///
    /// 生成了会怎样：文件解不开 → 报「文件坏了」，而真相是「钥匙丢了」。
    /// 玩家会去修那份没坏的文件，而真正的钥匙已经换成了新的。
    #[test]
    fn reading_a_seed_never_creates_one() {
        let dir = crate::testutil::fresh_dir("seal-read-only");
        let err = load_seed(&dir).unwrap_err();
        assert!(
            err.contains(SEED_FILE),
            "错误里要说清缺的是哪个文件：{}",
            err
        );
        assert!(
            !dir.join(SEED_FILE).exists(),
            "读路径不该凭空造出一把新钥匙"
        );

        // 写路径照旧会生成，而且生成之后读得到
        let made = load_or_create_seed(&dir).unwrap();
        assert_eq!(load_seed(&dir).unwrap(), made);
    }
}
