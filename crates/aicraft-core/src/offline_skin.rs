//! 离线账户皮肤：配置、取图、版本属性映射、本地会话服务与辅助进程。
//!
//! 离线账户没有正版令牌，游戏原本只会向 Mojang 的会话服务器询问皮肤，
//! 自然查不到这个离线 UUID。这里的办法是**不改游戏文件、不改离线 UUID**：
//! 启动时给 JVM 加一组 `-Dminecraft.api.*.host` 系统属性，把客户端的会话
//! 查询指到本机一个只读的小 HTTP 服务上，由它按离线 UUID 返回带 textures
//! 的档案。皮肤贴图与配置存在 `accounts_dir()/offline-skins/<uuid>/`。
//!
//! 两点边界：
//!
//! - 只有 1.16 起的原版 authlib 认这些系统属性，且要求按版本成套提供；
//!   1.15.2 及以下地址硬编码，`api_host_args` 返回 `None`，启动走原路径。
//! - 启动器默认会在游戏窗口出现后退出，本地服务必须由独立辅助进程托管
//!   （同一个 exe 带 `--offline-skin-server` 启动），随游戏进程退出而退出。

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::auth::Http;
use crate::json::{self, Json};
use crate::skinservice::{self, Variant};

/// 按正版玩家名查 UUID 的接口前缀（Mojang 公共接口）。
pub const LOOKUP_ENDPOINT: &str = "https://api.mojang.com/users/profiles/minecraft";
/// 辅助进程的隐藏参数：出现它时 `main` 不建窗口，直接跑本地皮肤服务。
pub const HELPER_FLAG: &str = "--offline-skin-server";
/// 26.3 起服务发现文档的本地路径。
pub const DISCOVERY_PATH: &str = "/minecraft/client";

/// 离线皮肤的来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// 从内置的 18 张原版默认皮肤里随机抽一张（抽到后固定下来）。
    Random,
    /// 宽臂 Steve。
    Steve,
    /// 细臂 Alex。
    Alex,
    /// 按正版玩家名拉取的正版皮肤。
    Official,
    /// 本地 PNG。
    Custom,
}

impl Source {
    pub const ALL: [Source; 5] = [
        Source::Random,
        Source::Steve,
        Source::Alex,
        Source::Official,
        Source::Custom,
    ];

    /// 存盘与界面选项的稳定标识。
    pub fn id(self) -> &'static str {
        match self {
            Source::Random => "random",
            Source::Steve => "steve",
            Source::Alex => "alex",
            Source::Official => "official",
            Source::Custom => "custom",
        }
    }

    pub fn parse(text: &str) -> Option<Source> {
        match text {
            "random" => Some(Source::Random),
            "steve" => Some(Source::Steve),
            "alex" => Some(Source::Alex),
            "official" => Some(Source::Official),
            "custom" => Some(Source::Custom),
            _ => None,
        }
    }

    /// 给界面看的名字。
    pub fn label(self) -> &'static str {
        match self {
            Source::Random => "随机",
            Source::Steve => "Steve",
            Source::Alex => "Alex",
            Source::Official => "正版皮肤",
            Source::Custom => "自定义",
        }
    }
}

/// 一个离线账户保存下来的皮肤配置。贴图本身在 `skin.png`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkinConfig {
    pub source: Source,
    /// 只有来源是正版皮肤时才非空：上次查询的正版玩家名。
    pub official_name: String,
    /// 宽臂（Classic）或细臂（Slim）。
    pub variant: Variant,
}

/// 所有离线皮肤的根目录：`accounts_dir()/offline-skins/`。
pub fn root_dir(accounts_dir: &Path) -> PathBuf {
    accounts_dir.join("offline-skins")
}

/// 某个离线账户的皮肤目录。
pub fn dir_for(accounts_dir: &Path, uuid: &str) -> PathBuf {
    root_dir(accounts_dir).join(account_dir(uuid))
}

/// 贴图文件路径。
pub fn png_path(accounts_dir: &Path, uuid: &str) -> PathBuf {
    dir_for(accounts_dir, uuid).join("skin.png")
}

/// 配置文件路径。
pub fn config_path(accounts_dir: &Path, uuid: &str) -> PathBuf {
    dir_for(accounts_dir, uuid).join("config.json")
}

/// 账号 id 落到目录名上的那一段：和皮肤库同一套规矩，怪字符换成哈希。
fn account_dir(account: &str) -> String {
    let plain = !account.is_empty()
        && account
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_');
    if plain {
        account.to_ascii_lowercase()
    } else {
        format!("x-{}", &crate::sha256::sha256_hex(account.as_bytes())[..16])
    }
}

/// 读某个离线账户的配置。文件不在、读不了、内容坏了都当作「没有配置」。
pub fn load(accounts_dir: &Path, uuid: &str) -> Option<SkinConfig> {
    let text = std::fs::read_to_string(config_path(accounts_dir, uuid)).ok()?;
    let root = json::parse(&text).ok()?;
    let source = Source::parse(root.get("source")?.as_str()?)?;
    let variant = root
        .get("variant")
        .and_then(Json::as_str)
        .and_then(Variant::parse)
        .unwrap_or(Variant::Classic);
    let official_name = root
        .get("official_name")
        .and_then(Json::as_str)
        .unwrap_or_default()
        .to_string();
    Some(SkinConfig {
        source,
        official_name,
        variant,
    })
}

/// 读某个离线账户的贴图原图。没有或读不了返回 `None`。
pub fn load_png(accounts_dir: &Path, uuid: &str) -> Option<Vec<u8>> {
    std::fs::read(png_path(accounts_dir, uuid)).ok()
}

/// 保存配置与贴图。贴图先过原版尺寸检查；两个文件都先写临时文件再改名，
/// 中途失败不会留下半截内容。
pub fn save(accounts_dir: &Path, uuid: &str, config: &SkinConfig, png: &[u8]) -> Result<(), String> {
    skinservice::check_skin_png(png)?;
    let dir = dir_for(accounts_dir, uuid);
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("无法创建离线皮肤目录 {}：{}", dir.display(), e))?;
    write_atomic(&dir.join("skin.png"), png)?;
    let value = Json::Object(vec![
        ("version".to_string(), Json::Number(1.0)),
        ("source".to_string(), Json::Str(config.source.id().to_string())),
        (
            "official_name".to_string(),
            Json::Str(config.official_name.clone()),
        ),
        (
            "variant".to_string(),
            Json::Str(config.variant.as_str().to_string()),
        ),
    ]);
    write_atomic(&dir.join("config.json"), json::write(&value).as_bytes())
}

/// 删掉某个离线账户的整份皮肤数据（删账号时调用）。
pub fn purge(accounts_dir: &Path, uuid: &str) -> Result<(), String> {
    let dir = dir_for(accounts_dir, uuid);
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("无法删除离线皮肤：{}", e)),
    }
}

/// 先写同目录临时文件再改名。
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("offline-skin");
    let tmp = path.with_file_name(format!("{}.tmp", name));
    std::fs::write(&tmp, bytes).map_err(|e| format!("无法写入 {}：{}", tmp.display(), e))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("无法保存 {}：{}", path.display(), e)
    })
}

/// 内置皮肤：随机（用 `seed` 抽一张）、Steve（宽臂）、Alex（细臂）。
///
/// 抽签与落地分开：`seed` 由调用方给（界面用 [`fresh_seed`]），落地后贴图
/// 与模型原样存进 `skin.png` / `config.json`，以后不再重抽。
pub fn builtin_skin(source: Source, seed: u64) -> Option<(&'static [u8], Variant)> {
    let skins = &crate::skin::DEFAULT_SKINS;
    let pick = match source {
        Source::Random => Some((seed % skins.len() as u64) as usize),
        Source::Steve => skins.iter().position(|s| s.name == "steve" && !s.slim),
        Source::Alex => skins.iter().position(|s| s.name == "alex" && s.slim),
        Source::Official | Source::Custom => None,
    }?;
    let skin = &skins[pick];
    Some((
        skin.png,
        if skin.slim {
            Variant::Slim
        } else {
            Variant::Classic
        },
    ))
}

/// 「随机」用的一颗新种子：时间与账号 id 混在一起，不必引入随机数库。
pub fn fresh_seed(uuid: &str) -> u64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in uuid.bytes().chain(now.to_le_bytes()) {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// 正版玩家的档案（已从 sessionserver 解出贴图地址与手臂模型）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfficialProfile {
    /// 32 位无连字符小写 UUID。
    pub id: String,
    /// 正版名（以接口返回为准，可能和输入的大小写不同）。
    pub name: String,
    pub skin_url: String,
    /// 贴图 metadata 里是否声明了 `slim`。
    pub slim: bool,
}

/// 已取回并通过校验的正版皮肤。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfficialSkin {
    pub id: String,
    pub name: String,
    pub png: Vec<u8>,
    pub variant: Variant,
}

/// 正版玩家名：3 至 16 位 ASCII 字母、数字或下划线。
pub fn valid_player_name(name: &str) -> bool {
    let name = name.trim();
    (3..=16).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// 按玩家名查 UUID，再读会话服务器的皮肤档案。只走注入的 [`Http`]，
/// 不下载贴图（下载那一步在 [`lookup_official`]）。
pub fn lookup_official_profile(http: &dyn Http, name: &str) -> Result<OfficialProfile, String> {
    let name = name.trim();
    if !valid_player_name(name) {
        return Err("正版玩家名应为 3 至 16 位字母、数字或下划线。".to_string());
    }
    let url = format!("{}/{}", LOOKUP_ENDPOINT, name);
    let response = http
        .get(&url, &[("Accept", "application/json")])
        .map_err(|e| format!("查询正版玩家失败：{}", e.message))?;
    match response.status {
        200 => {}
        204 | 404 => return Err(format!("未找到名为「{}」的正版玩家。", name)),
        429 => return Err("正版皮肤查询过于频繁，请稍后再试。".to_string()),
        status => return Err(format!("正版皮肤服务返回状态码 {}。", status)),
    }
    let root = json::parse(&response.body)
        .map_err(|_| "正版玩家档案不是合法的 JSON。".to_string())?;
    let id = root
        .get("id")
        .and_then(Json::as_str)
        .map(normalize_uuid)
        .filter(|id| id.len() == 32)
        .ok_or_else(|| "正版玩家档案中缺少有效的 id。".to_string())?;
    let real_name = root
        .get("name")
        .and_then(Json::as_str)
        .unwrap_or(name)
        .to_string();

    let profile_url = crate::skin::profile_url(None, &id);
    let response = http
        .get(&profile_url, &[("Accept", "application/json")])
        .map_err(|e| format!("读取正版皮肤档案失败：{}", e.message))?;
    match response.status {
        200 => {}
        204 | 404 => return Err("该正版玩家尚未设置皮肤。".to_string()),
        429 => return Err("正版皮肤查询过于频繁，请稍后再试。".to_string()),
        status => return Err(format!("正版皮肤服务返回状态码 {}。", status)),
    }
    let (skin_url, slim) = crate::skin::skin_texture_from_profile(&response.body)?;
    Ok(OfficialProfile {
        id,
        name: real_name,
        skin_url,
        slim,
    })
}

/// 校验下载回来的正版贴图并定下手臂模型。64×32 的老皮肤没有细臂一说。
pub fn finish_official(profile: &OfficialProfile, png: Vec<u8>) -> Result<OfficialSkin, String> {
    let shape = skinservice::check_skin_png(&png)?;
    let variant = if shape.height == 64 && profile.slim {
        Variant::Slim
    } else {
        Variant::Classic
    };
    Ok(OfficialSkin {
        id: profile.id.clone(),
        name: profile.name.clone(),
        png,
        variant,
    })
}

/// 完整取回一张正版皮肤：查名 → 读档案 → 下载并校验 PNG。
pub fn lookup_official(http: &dyn Http, name: &str) -> Result<OfficialSkin, String> {
    let profile = lookup_official_profile(http, name)?;
    let png = skinservice::fetch_skin_png(&profile.skin_url)?;
    finish_official(&profile, png)
}

fn normalize_uuid(text: &str) -> String {
    text.chars()
        .filter(|c| *c != '-')
        .flat_map(|c| c.to_lowercase())
        .collect()
}

// ---- 版本 → 系统属性 ----

/// 成套系统属性的版本段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiHosts {
    /// 1.16 ~ 1.16.3：auth、account、session。
    V1160,
    /// 1.16.4 ~ 1.20.1：auth、account、session、services。
    V1164,
    /// 1.20.2：account、session、services。
    V1202,
    /// 1.20.3 ~ 1.21.8：session、services。
    V1203,
    /// 1.21.9 ~ 26.2：session、services、profiles。
    V1219,
    /// 26.3 起：只认 `discovery.host`。
    Discovery,
}

/// 离线皮肤受支持的游戏版本范围，面板提示与启动日志共用这一句，避免口径漂移。
///
/// 界面只写简洁的「1.16+」：与 [`api_hosts_for`] 返回 `Some` 的区间一致，1.x 从
/// 1.16 起，26.x 整段（26.3 起改走 discovery）都算在内；具体走哪段系统属性由
/// `api_hosts_for` 决定。1.15.2 及以下、认不出的版本号不在其中。
pub const SUPPORTED_VERSIONS: &str = "1.16+";

/// 把版本号读成 `(主, 次, 补丁)`。只取前导的数字段，`26.4-snapshot-1`
/// 这类快照后缀忽略；认不出来返回 `None`（不注入，走原路径）。
pub fn parse_release(version_id: &str) -> Option<(u32, u32, u32)> {
    let head = version_id.trim().split(['-', ' ']).next()?.trim();
    let mut parts = head.split('.');
    let major: u32 = parts.next()?.parse().ok()?;
    let minor: u32 = parts.next()?.parse().ok()?;
    let patch: u32 = match parts.next() {
        Some(part) => part.parse().ok()?,
        None => 0,
    };
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// 某个原版版本该用哪一段系统属性。`None` 表示不支持（1.15.2 及以下、
/// 或认不出的版本号），调用方应完全走原路径。
pub fn api_hosts_for(version_id: &str) -> Option<ApiHosts> {
    let (major, minor, patch) = parse_release(version_id)?;
    match major {
        1 => {
            if (minor, patch) < (16, 0) {
                None
            } else if (minor, patch) <= (16, 3) {
                Some(ApiHosts::V1160)
            } else if (minor, patch) <= (20, 1) {
                Some(ApiHosts::V1164)
            } else if (minor, patch) == (20, 2) {
                Some(ApiHosts::V1202)
            } else if (minor, patch) <= (21, 8) {
                Some(ApiHosts::V1203)
            } else {
                Some(ApiHosts::V1219)
            }
        }
        major if major >= 26 => {
            if (major, minor, patch) >= (26, 3, 0) {
                Some(ApiHosts::Discovery)
            } else {
                Some(ApiHosts::V1219)
            }
        }
        _ => None,
    }
}

/// 给 `base_url`（如 `http://127.0.0.1:34567`）生成这一版本段要求的整套
/// `-Dminecraft.api.*.host` 参数；不支持则 `None`。authlib 要求成套提供，
/// 缺一个就会整体回退到官方地址，所以这里宁可一段一个列表。
pub fn api_host_args(version_id: &str, base_url: &str) -> Option<Vec<String>> {
    let band = api_hosts_for(version_id)?;
    let base = base_url.trim_end_matches('/');
    let fixed = |name: &str| format!("-Dminecraft.api.{}.host={}", name, base);
    Some(match band {
        ApiHosts::V1160 => vec![fixed("auth"), fixed("account"), fixed("session")],
        ApiHosts::V1164 => vec![
            fixed("auth"),
            fixed("account"),
            fixed("session"),
            fixed("services"),
        ],
        ApiHosts::V1202 => vec![fixed("account"), fixed("session"), fixed("services")],
        ApiHosts::V1203 => vec![fixed("session"), fixed("services")],
        ApiHosts::V1219 => vec![fixed("session"), fixed("services"), fixed("profiles")],
        ApiHosts::Discovery => vec![format!(
            "-Dminecraft.api.discovery.host={}{}",
            base, DISCOVERY_PATH
        )],
    })
}

// ---- 本地只读 HTTP 会话服务 ----

/// 本地会话服务要提供的一条离线皮肤。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkinEntry {
    /// 离线 UUID（32 位十六进制，带不带连字符都行，进服务前会归一化）。
    pub uuid: String,
    pub name: String,
    pub variant: Variant,
    pub png: Vec<u8>,
}

/// 标准 base64（带补位），textures 属性要求普通字母表。
pub fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// textures 属性里那段 JSON（base64 之前）。细臂才带 `metadata.model`。
pub fn skin_textures_payload(entry: &SkinEntry, base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    let uuid = normalize_uuid(&entry.uuid);
    let mut skin = vec![(
        "url".to_string(),
        Json::Str(format!("{}/skin/{}.png", base, uuid)),
    )];
    if entry.variant == Variant::Slim {
        skin.push((
            "metadata".to_string(),
            Json::Object(vec![("model".to_string(), Json::Str("slim".to_string()))]),
        ));
    }
    let payload = Json::Object(vec![
        ("timestamp".to_string(), Json::Number(now_millis() as f64)),
        ("profileId".to_string(), Json::Str(uuid)),
        ("profileName".to_string(), Json::Str(entry.name.clone())),
        (
            "textures".to_string(),
            Json::Object(vec![("SKIN".to_string(), Json::Object(skin))]),
        ),
    ]);
    json::write(&payload)
}

/// `GET /session/minecraft/profile/<uuid>` 的响应正文。
pub fn profile_response(entry: &SkinEntry, base_url: &str) -> String {
    let uuid = normalize_uuid(&entry.uuid);
    let value = base64_encode(skin_textures_payload(entry, base_url).as_bytes());
    let body = Json::Object(vec![
        ("id".to_string(), Json::Str(uuid)),
        ("name".to_string(), Json::Str(entry.name.clone())),
        (
            "properties".to_string(),
            Json::Array(vec![Json::Object(vec![
                ("name".to_string(), Json::Str("textures".to_string())),
                ("value".to_string(), Json::Str(value)),
            ])]),
        ),
    ]);
    json::write(&body)
}

/// 26.3+ 的服务发现文档（`GET /minecraft/client`）。
///
/// 结构照 26.3 实际使用的 authlib 记录：顶层是 `environment`、`product`
/// 与 `discovery`；`discovery` 里每个服务名下面**唯一**的字段是
/// `endpoints`（服务名 → 端点表），端点只有 `uri` 或 `validUris`。客户端按
/// `discovery.getEndpoint(service, key)` 取端点，少掉 `endpoints` 这一层
/// 就会解析出 null，启动时在 `MinecraftServicesDiscoveryService` 抛 NPE。
///
/// 只有两处指向本机：
/// - `session.getProfileById`：按离线 UUID 返回带 textures 的档案；
/// - `profiles.getTexture.validUris`：在官方两条之外追加本地前缀
///   `{base}/skin/{textureId}`，`isAllowedTextureDomain` 把模板里的
///   `{textureId}` 换成空串后按前缀匹配，这样本地贴图地址才不会被判
///   「Textures payload url is invalid」。
///
/// 其余端点一律保持官方真实地址，静态拼装、不联网。`verify` / `join` 等
/// 用离线占位令牌访问会返回 401，由游戏自行忽略。26.3 的 `Discovery`
/// 记录没有 `signaling` 字段（Gson 忽略未知字段），这里不写。
pub fn discovery_document(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    let endpoint = |uri: String| Json::Object(vec![("uri".to_string(), Json::Str(uri))]);
    let service = |endpoints: Vec<(&str, Json)>| {
        Json::Object(vec![(
            "endpoints".to_string(),
            Json::Object(
                endpoints
                    .into_iter()
                    .map(|(key, value)| (key.to_string(), value))
                    .collect(),
            ),
        )])
    };
    let discovery = Json::Object(vec![
        ("product".to_string(), Json::Str("minecraft".to_string())),
        (
            "authentication".to_string(),
            service(vec![
                (
                    "getPublicKeys",
                    endpoint("https://api.minecraftservices.com/publickeys".to_string()),
                ),
                (
                    "loginXbox",
                    endpoint(
                        "https://api.minecraftservices.com/authentication/login_with_xbox"
                            .to_string(),
                    ),
                ),
            ]),
        ),
        (
            "session".to_string(),
            service(vec![
                (
                    "getProfileById",
                    endpoint(format!("{}/session/minecraft/profile/{{profileId}}", base)),
                ),
                (
                    "verify",
                    endpoint(
                        "https://sessionserver.mojang.com/session/minecraft/hasJoined"
                            .to_string(),
                    ),
                ),
                (
                    "join",
                    endpoint(
                        "https://sessionserver.mojang.com/session/minecraft/join".to_string(),
                    ),
                ),
            ]),
        ),
        (
            "player".to_string(),
            service(vec![
                (
                    "updatePresence",
                    endpoint("https://api.minecraftservices.com/presence".to_string()),
                ),
                (
                    "sendReport",
                    endpoint("https://api.minecraftservices.com/player/report".to_string()),
                ),
                (
                    "getAttributes",
                    endpoint("https://api.minecraftservices.com/player/attributes".to_string()),
                ),
                (
                    "getFriends",
                    endpoint("https://api.minecraftservices.com/friends".to_string()),
                ),
                (
                    "getCertificates",
                    endpoint(
                        "https://api.minecraftservices.com/player/certificates".to_string(),
                    ),
                ),
                (
                    "updateAttributes",
                    endpoint("https://api.minecraftservices.com/player/attributes".to_string()),
                ),
                (
                    "updateFriends",
                    endpoint("https://api.minecraftservices.com/friends".to_string()),
                ),
                (
                    "getBlocklist",
                    endpoint("https://api.minecraftservices.com/privacy/blocklist".to_string()),
                ),
            ]),
        ),
        (
            "profiles".to_string(),
            service(vec![
                (
                    "getManyByName",
                    endpoint("https://api.mojang.com/profiles/minecraft".to_string()),
                ),
                (
                    "getByName",
                    endpoint("https://api.mojang.com/users/profiles/minecraft/{name}".to_string()),
                ),
                (
                    "getTexture",
                    Json::Object(vec![(
                        "validUris".to_string(),
                        Json::Array(vec![
                            Json::Str("https://textures.minecraft.net/texture/{textureId}".to_string()),
                            Json::Str("http://textures.minecraft.net/texture/{textureId}".to_string()),
                            Json::Str(format!("{}/skin/{{textureId}}", base)),
                        ]),
                    )]),
                ),
            ]),
        ),
        (
            "telemetry".to_string(),
            service(vec![(
                "sendEvents",
                endpoint("https://api.minecraftservices.com/events".to_string()),
            )]),
        ),
    ]);
    let doc = Json::Object(vec![
        ("environment".to_string(), Json::Str("prod".to_string())),
        ("product".to_string(), Json::Str("minecraft".to_string())),
        ("discovery".to_string(), discovery),
    ]);
    json::write(&doc)
}

/// 把一条原始 HTTP 请求变成响应字节。只处理 `GET`，响应后即断开。
///
/// 纯函数，不碰网络：测试可以直接断言字节，真实服务只是把结果写回 socket。
pub fn respond(
    entries: &HashMap<String, SkinEntry>,
    base_url: &str,
    request: &[u8],
) -> Vec<u8> {
    let text = String::from_utf8_lossy(request);
    let first = text.lines().next().unwrap_or("").trim_end_matches('\r');
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    if method.is_empty() || target.is_empty() {
        return http_response(400, "Bad Request", "text/plain; charset=utf-8", b"");
    }
    if method != "GET" {
        return http_response(
            405,
            "Method Not Allowed",
            "text/plain; charset=utf-8",
            b"",
        );
    }
    let path = target.split('?').next().unwrap_or("");
    if path == DISCOVERY_PATH {
        return http_response(
            200,
            "OK",
            "application/json; charset=utf-8",
            discovery_document(base_url).as_bytes(),
        );
    }
    if let Some(rest) = path.strip_prefix("/session/minecraft/profile/") {
        if rest.is_empty() || rest.contains('/') {
            return http_response(404, "Not Found", "text/plain; charset=utf-8", b"");
        }
        let uuid = normalize_uuid(rest);
        return match entries.get(&uuid) {
            Some(entry) => http_response(
                200,
                "OK",
                "application/json; charset=utf-8",
                profile_response(entry, base_url).as_bytes(),
            ),
            None => http_response(204, "No Content", "", b""),
        };
    }
    if let Some(rest) = path.strip_prefix("/skin/") {
        if let Some(stem) = rest.strip_suffix(".png") {
            if !stem.is_empty() && !stem.contains('/') {
                if let Some(entry) = entries.get(&normalize_uuid(stem)) {
                    return http_response(200, "OK", "image/png", &entry.png);
                }
            }
        }
        return http_response(404, "Not Found", "text/plain; charset=utf-8", b"");
    }
    http_response(404, "Not Found", "text/plain; charset=utf-8", b"")
}

fn http_response(status: u16, reason: &str, content_type: &str, body: &[u8]) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {} {}\r\n", status, reason).into_bytes();
    if !content_type.is_empty() {
        out.extend_from_slice(format!("Content-Type: {}\r\n", content_type).as_bytes());
    }
    out.extend_from_slice(format!("Content-Length: {}\r\n", body.len()).as_bytes());
    out.extend_from_slice(b"Cache-Control: no-store\r\nConnection: close\r\n\r\n");
    out.extend_from_slice(body);
    out
}

/// 跑在后台线程里的本地只读 HTTP 服务。绑定 `127.0.0.1:0`（随机端口），
/// 只接受本机回环上的连接。
pub struct SkinServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl SkinServer {
    /// 启动本地只读服务（不写访问日志）。
    pub fn start(entries: Vec<SkinEntry>) -> Result<SkinServer, String> {
        Self::start_logged(entries, None)
    }

    /// 启动本地只读服务，并把每个到达的请求追加到 `log` 指定的会话日志，
    /// 形如 `GET /minecraft/client -> 200`、`GET /skin/<uuid>.png -> 200`。
    ///
    /// 日志只记方法、目标与状态码，不记请求头；写日志失败静默忽略，
    /// 不会影响服务应答。`log` 为 `None` 时与 [`SkinServer::start`] 相同。
    pub fn start_logged(
        entries: Vec<SkinEntry>,
        log: Option<PathBuf>,
    ) -> Result<SkinServer, String> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("无法绑定本地皮肤服务端口：{}", e))?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("无法读取本地皮肤服务端口：{}", e))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("无法配置本地皮肤服务：{}", e))?;
        let entries: HashMap<String, SkinEntry> = entries
            .into_iter()
            .map(|entry| (normalize_uuid(&entry.uuid), entry))
            .collect();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            let base_url = format!("http://127.0.0.1:{}", addr.port());
            while !stop_thread.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = serve_connection(stream, &entries, &base_url, log.as_deref());
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(SkinServer {
            addr,
            stop,
            handle: Some(handle),
        })
    }

    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.addr.port())
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // 叫醒还在 poll 的 accept 循环。
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(200));
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for SkinServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn serve_connection(
    mut stream: TcpStream,
    entries: &HashMap<String, SkinEntry>,
    base_url: &str,
    log: Option<&Path>,
) -> std::io::Result<()> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let n = match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                break;
            }
            Err(e) => return Err(e),
        };
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() >= 16384 {
            break;
        }
    }
    if buf.is_empty() {
        return Ok(());
    }
    let response = respond(entries, base_url, &buf);
    if let Some(path) = log
        && let Some(line) = access_log_line(&buf, &response)
    {
        append_log(path, &line);
    }
    stream.write_all(&response)?;
    stream.flush()?;
    let _ = stream.shutdown(Shutdown::Both);
    Ok(())
}

/// 一条访问日志：`<方法> <目标> -> <状态码>`。请求行不完整时目标记作 `-`。
fn access_log_line(request: &[u8], response: &[u8]) -> Option<String> {
    let request = String::from_utf8_lossy(request);
    let mut parts = request
        .lines()
        .next()?
        .trim_end_matches('\r')
        .split_whitespace();
    let method = parts.next()?;
    if method.is_empty() {
        return None;
    }
    let target = parts.next().unwrap_or("-");
    let response = String::from_utf8_lossy(response);
    let status = response.split_whitespace().nth(1)?;
    Some(format!("{} {} -> {}", method, target, status))
}

// ---- 辅助进程：快照、拉起、监视游戏 ----

/// 把一个离线账户的皮肤写成交给辅助进程的快照（单条）。
pub fn write_snapshot(
    path: &Path,
    uuid: &str,
    name: &str,
    variant: Variant,
    png_path: &Path,
) -> Result<(), String> {
    let entry = Json::Object(vec![
        ("uuid".to_string(), Json::Str(normalize_uuid(uuid))),
        ("name".to_string(), Json::Str(name.to_string())),
        (
            "variant".to_string(),
            Json::Str(variant.as_str().to_string()),
        ),
        (
            "png".to_string(),
            Json::Str(png_path.to_string_lossy().into_owned()),
        ),
    ]);
    let doc = Json::Object(vec![("entries".to_string(), Json::Array(vec![entry]))]);
    write_atomic(path, json::write(&doc).as_bytes())
}

/// 读快照并把贴图读进内存；缺失或坏掉的条目跳过，一条都不剩算失败。
pub fn read_snapshot(path: &Path) -> Result<Vec<SkinEntry>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("无法读取皮肤服务快照：{}", e))?;
    let root = json::parse(&text).map_err(|e| format!("皮肤服务快照无法解析：{}", e))?;
    let mut out = Vec::new();
    for item in root
        .get("entries")
        .and_then(Json::as_array)
        .unwrap_or(&[])
    {
        let Some(uuid) = item.get("uuid").and_then(Json::as_str) else {
            continue;
        };
        let Some(name) = item.get("name").and_then(Json::as_str) else {
            continue;
        };
        let Some(png_path) = item.get("png").and_then(Json::as_str) else {
            continue;
        };
        let Ok(png) = std::fs::read(png_path) else {
            continue;
        };
        let variant = item
            .get("variant")
            .and_then(Json::as_str)
            .and_then(Variant::parse)
            .unwrap_or(Variant::Classic);
        out.push(SkinEntry {
            uuid: normalize_uuid(uuid),
            name: name.to_string(),
            variant,
            png,
        });
    }
    if out.is_empty() {
        return Err("皮肤服务快照中没有可用的皮肤。".to_string());
    }
    Ok(out)
}

fn arg_value(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

/// 命令行走辅助进程模式的入口：有 `--offline-skin-server` 就返回退出码，
/// 否则返回 `None` 让 `main` 继续开窗口。放在 core 里，方便整体单测。
pub fn helper_main(args: &[String]) -> Option<i32> {
    if !args.iter().any(|a| a == HELPER_FLAG) {
        return None;
    }
    Some(run_helper(args))
}

fn run_helper(args: &[String]) -> i32 {
    let (Some(snapshot), Some(ready), Some(pidfile)) = (
        arg_value(args, "--snapshot"),
        arg_value(args, "--ready"),
        arg_value(args, "--pidfile"),
    ) else {
        return 2;
    };
    let log = arg_value(args, "--log").map(PathBuf::from);
    let note = |msg: &str| {
        if let Some(path) = &log {
            append_log(path, msg);
        }
    };
    let entries = match read_snapshot(Path::new(&snapshot)) {
        Ok(entries) => entries,
        Err(e) => {
            note(&format!("启动失败：{}", e));
            return 2;
        }
    };
    let server = match SkinServer::start_logged(entries, log.clone()) {
        Ok(server) => server,
        Err(e) => {
            note(&format!("启动失败：{}", e));
            return 3;
        }
    };
    if let Err(e) = write_atomic(Path::new(&ready), format!("port={}\n", server.port()).as_bytes()) {
        note(&format!("无法写入就绪文件：{}", e));
        return 4;
    }
    note(&format!("本地会话服务已就绪：{}", server.base_url()));

    // 等启动器把游戏 PID 写进 pidfile。写 0 表示本次没拉起游戏，直接退出。
    let deadline = std::time::Instant::now() + Duration::from_secs(90);
    let mut game_pid: Option<u32> = None;
    while std::time::Instant::now() < deadline {
        if let Ok(text) = std::fs::read_to_string(&pidfile) {
            match text.trim().parse::<u32>() {
                Ok(0) => {
                    note("启动器取消了本次启动，辅助进程退出。");
                    break;
                }
                Ok(pid) => {
                    game_pid = Some(pid);
                    break;
                }
                Err(_) => {}
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if let Some(pid) = game_pid {
        note(&format!("开始监视游戏进程 {}", pid));
        while process_alive(pid) {
            std::thread::sleep(Duration::from_millis(500));
        }
        note("游戏进程已退出，辅助进程退出。");
    } else {
        note("未等到游戏进程，辅助进程退出。");
    }
    drop(server);
    let _ = std::fs::remove_file(&pidfile);
    let _ = std::fs::remove_file(&ready);
    let _ = std::fs::remove_file(&snapshot);
    0
}

fn append_log(path: &Path, msg: &str) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{} {}", crate::logging::now(), msg);
    }
}

/// 游戏进程还在不在。Windows 上用 `tasklist` 按 PID 查（无窗口），查不出来
/// 时宁可当作还活着，不提前撤掉服务；其它平台看 `/proc`。
fn process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let output = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {}", pid), "/NH", "/FO", "CSV"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        match output {
            Ok(out) => {
                let text = String::from_utf8_lossy(&out.stdout);
                let want = pid.to_string();
                text.lines().any(|line| {
                    line.split(',')
                        .nth(1)
                        .map(|field| field.trim().trim_matches('"') == want)
                        .unwrap_or(false)
                })
            }
            Err(_) => true,
        }
    }
    #[cfg(not(windows))]
    {
        Path::new(&format!("/proc/{}", pid)).exists()
    }
}

/// 启动器这一侧对辅助进程的句柄：自动清理快照与就绪文件，并在游戏没拉起来
/// 时通知辅助进程退出。
pub struct SkinHelper {
    base_url: String,
    snapshot: PathBuf,
    ready: PathBuf,
    pidfile: PathBuf,
    child: Option<std::process::Child>,
    game_started: bool,
}

impl SkinHelper {
    /// 拉起辅助进程并等它就绪（最多 3 秒）。它只提供这一个离线账户的皮肤：
    /// 贴图是 `accounts_dir()/offline-skins/<uuid>/skin.png`，快照里记离线
    /// 玩家名与手臂模型。失败时返回可读的错误，调用方应放弃注入、照原路径启动。
    pub fn start(
        accounts_dir: &Path,
        uuid: &str,
        name: &str,
        variant: Variant,
    ) -> Result<SkinHelper, String> {
        let run = root_dir(accounts_dir).join("run");
        std::fs::create_dir_all(&run)
            .map_err(|e| format!("无法创建皮肤服务运行目录：{}", e))?;
        let tag = format!("{}-{}", std::process::id(), now_millis());
        let snapshot = run.join(format!("session-{}.json", tag));
        let ready = run.join(format!("session-{}.ready", tag));
        let pidfile = run.join(format!("session-{}.pid", tag));
        let log = run.join(format!("session-{}.log", tag));
        write_snapshot(&snapshot, uuid, name, variant, &png_path(accounts_dir, uuid))?;
        let exe = std::env::current_exe()
            .map_err(|e| format!("无法定位启动器可执行文件：{}", e))?;
        let child = crate::spawn::silent(exe)
            .arg(HELPER_FLAG)
            .arg("--snapshot")
            .arg(&snapshot)
            .arg("--ready")
            .arg(&ready)
            .arg("--pidfile")
            .arg(&pidfile)
            .arg("--log")
            .arg(&log)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("无法启动皮肤服务辅助进程：{}", e))?;
        let mut helper = SkinHelper {
            base_url: String::new(),
            snapshot,
            ready,
            pidfile,
            child: Some(child),
            game_started: false,
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let mut port: Option<u16> = None;
        while std::time::Instant::now() < deadline {
            if let Ok(text) = std::fs::read_to_string(&helper.ready) {
                if let Some(value) = text.trim().strip_prefix("port=") {
                    if let Ok(parsed) = value.trim().parse::<u16>() {
                        port = Some(parsed);
                        break;
                    }
                }
            }
            if let Some(child) = helper.child.as_mut() {
                if let Ok(Some(_)) = child.try_wait() {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let Some(port) = port else {
            let detail = std::fs::read_to_string(&log).unwrap_or_default();
            let _ = std::fs::remove_file(&log);
            let detail = detail.trim();
            return Err(if detail.is_empty() {
                "离线皮肤服务未能在限定时间内就绪。".to_string()
            } else {
                format!("离线皮肤服务未能启动：{}", detail)
            });
        };
        helper.base_url = format!("http://127.0.0.1:{}", port);
        let _ = std::fs::remove_file(&log);
        Ok(helper)
    }

    /// 注入用的基地址，形如 `http://127.0.0.1:<port>`。
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// 游戏进程起来后把 PID 交给辅助进程：它每半秒看一眼，进程没了就退出。
    pub fn watch_game(&mut self, pid: u32) {
        self.game_started = true;
        let _ = write_atomic(&self.pidfile, format!("{}\n", pid).as_bytes());
    }
}

impl Drop for SkinHelper {
    fn drop(&mut self) {
        if !self.game_started {
            // 没拉起游戏：写 0 让辅助进程立刻收工，再兜底结束子进程。
            let _ = std::fs::write(&self.pidfile, "0\n");
            if let Some(mut child) = self.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        let _ = std::fs::remove_file(&self.ready);
        let _ = std::fs::remove_file(&self.snapshot);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::testutil::MockHttp;
    use crate::transport::HttpResponse;

    fn ok(status: u16, body: &str) -> HttpResponse {
        HttpResponse {
            status,
            body: body.to_string(),
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "aicraft-offline-skin-{}-{}",
            tag,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 造一张 RGBA8、不滤波的 PNG（存储块，不压缩），和 skinservice 的测试同款。
    fn skin_png(width: usize, height: usize) -> Vec<u8> {
        let mut raw = Vec::new();
        for _ in 0..height {
            raw.push(0);
            raw.extend(std::iter::repeat_n(0u8, width * 4));
        }
        let mut zlib = vec![0x78, 0x01];
        let mut rest = raw.as_slice();
        while !rest.is_empty() {
            let take = rest.len().min(65535);
            let (chunk, tail) = rest.split_at(take);
            let last = if tail.is_empty() { 1u8 } else { 0u8 };
            zlib.push(last);
            let len = chunk.len() as u16;
            zlib.extend_from_slice(&len.to_le_bytes());
            zlib.extend_from_slice(&(!len).to_le_bytes());
            zlib.extend_from_slice(chunk);
            rest = tail;
        }
        zlib.extend_from_slice(&[0, 0, 0, 0]);

        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&(width as u32).to_be_bytes());
        ihdr.extend_from_slice(&(height as u32).to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        crate::png::push_chunk(&mut out, b"IHDR", &ihdr);
        crate::png::push_chunk(&mut out, b"IDAT", &zlib);
        crate::png::push_chunk(&mut out, b"IEND", &[]);
        out
    }

    fn entry() -> SkinEntry {
        SkinEntry {
            uuid: "0123456789abcdef0123456789abcdef".to_string(),
            name: "星星".to_string(),
            variant: Variant::Slim,
            png: skin_png(64, 64),
        }
    }

    #[test]
    fn a_saved_config_and_picture_come_back_after_reopening() {
        let root = temp_dir("roundtrip");
        let png = skin_png(64, 64);
        let config = SkinConfig {
            source: Source::Official,
            official_name: "TKZC208".to_string(),
            variant: Variant::Slim,
        };
        save(&root, "abc", &config, &png).unwrap();
        assert_eq!(load(&root, "abc"), Some(config));
        assert_eq!(load_png(&root, "abc").as_deref(), Some(png.as_slice()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_broken_config_reads_as_no_config_and_a_bad_picture_is_refused() {
        let root = temp_dir("broken");
        assert_eq!(load(&root, "abc"), None);
        let dir = dir_for(&root, "abc");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.json"), "{not json").unwrap();
        assert_eq!(load(&root, "abc"), None);
        std::fs::write(dir.join("config.json"), "{\"source\":\"from-mars\"}").unwrap();
        assert_eq!(load(&root, "abc"), None);
        let config = SkinConfig {
            source: Source::Custom,
            official_name: String::new(),
            variant: Variant::Classic,
        };
        assert!(save(&root, "abc", &config, b"not a png").is_err());
        // 尺寸不对也拒收。
        assert!(save(&root, "abc", &config, &skin_png(32, 32)).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn purging_takes_the_whole_folder_and_missing_is_fine() {
        let root = temp_dir("purge");
        let png = skin_png(64, 64);
        let config = SkinConfig {
            source: Source::Random,
            official_name: String::new(),
            variant: Variant::Classic,
        };
        save(&root, "abc", &config, &png).unwrap();
        assert!(dir_for(&root, "abc").is_dir());
        purge(&root, "abc").unwrap();
        assert!(!dir_for(&root, "abc").exists());
        purge(&root, "abc").unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn weird_ids_cannot_escape_the_offline_skin_folder() {
        let root = temp_dir("escape");
        let weird = dir_for(&root, "../../evil");
        assert_eq!(weird.parent(), Some(root_dir(&root).as_path()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn random_covers_all_eighteen_builtin_skins_and_steve_alex_are_fixed() {
        let mut seen = std::collections::HashSet::new();
        for seed in 0..18u64 {
            let (png, _) = builtin_skin(Source::Random, seed).unwrap();
            seen.insert(png.as_ptr() as usize);
        }
        assert_eq!(seen.len(), 18);

        let (steve, steve_variant) = builtin_skin(Source::Steve, 0).unwrap();
        assert_eq!(steve_variant, Variant::Classic);
        assert_eq!(steve, crate::skin::DEFAULT_SKINS[15].png);

        let (alex, alex_variant) = builtin_skin(Source::Alex, 0).unwrap();
        assert_eq!(alex_variant, Variant::Slim);
        assert_eq!(alex, crate::skin::DEFAULT_SKINS[0].png);

        assert!(builtin_skin(Source::Custom, 0).is_none());
        assert!(builtin_skin(Source::Official, 0).is_none());
    }

    #[test]
    fn labels_and_ids_round_trip_for_every_source() {
        for source in Source::ALL {
            assert_eq!(Source::parse(source.id()), Some(source));
            assert!(!source.label().is_empty());
        }
        assert_eq!(Source::parse("nope"), None);
    }

    fn textures_profile(skin_url: &str, name: &str, id: &str, slim: bool) -> String {
        let payload = if slim {
            format!(
                "{{\"textures\":{{\"SKIN\":{{\"url\":\"{}\",\"metadata\":{{\"model\":\"slim\"}}}}}}}}",
                skin_url
            )
        } else {
            format!("{{\"textures\":{{\"SKIN\":{{\"url\":\"{}\"}}}}}}", skin_url)
        };
        let encoded = base64_encode(payload.as_bytes());
        format!(
            "{{\"id\":\"{}\",\"name\":\"{}\",\"properties\":[{{\"name\":\"textures\",\"value\":\"{}\"}}]}}",
            id, name, encoded
        )
    }

    #[test]
    fn an_official_name_is_resolved_through_lookup_and_profile() {
        let profile = textures_profile(
            "http://textures.minecraft.net/texture/abc",
            "TKZC208",
            "0123456789abcdef0123456789abcdef",
            true,
        );
        let http = MockHttp::new(vec![
            ok(200, "{\"id\":\"0123456789abcdef0123456789abcdef\",\"name\":\"TKZC208\"}"),
            ok(200, &profile),
        ]);
        let got = lookup_official_profile(&http, "tkzc208").unwrap();
        assert_eq!(got.id, "0123456789abcdef0123456789abcdef");
        assert_eq!(got.name, "TKZC208");
        assert_eq!(got.skin_url, "http://textures.minecraft.net/texture/abc");
        assert!(got.slim);
        let log = http.log.borrow();
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].1, "https://api.mojang.com/users/profiles/minecraft/tkzc208");
        assert_eq!(
            log[1].1,
            "https://sessionserver.mojang.com/session/minecraft/profile/0123456789abcdef0123456789abcdef"
        );

        // 贴图校验与模型：64×64 slim → 细臂；64×32 即使档案写 slim 也按经典。
        let png = skin_png(64, 64);
        let skin = finish_official(&got, png.clone()).unwrap();
        assert_eq!(skin.variant, Variant::Slim);
        assert_eq!(skin.png, png);
        let legacy = finish_official(&got, skin_png(64, 32)).unwrap();
        assert_eq!(legacy.variant, Variant::Classic);
        assert!(finish_official(&got, b"nope".to_vec()).is_err());
    }

    #[test]
    fn missing_players_rate_limits_and_bad_names_read_as_plain_messages() {
        for (status, expect) in [(204u16, "未找到"), (404, "未找到"), (429, "过于频繁"), (500, "500")] {
            let http = MockHttp::new(vec![ok(status, "")]);
            let err = lookup_official_profile(&http, "TKZC208").unwrap_err();
            assert!(err.contains(expect), "status {}: {}", status, err);
        }
        // 非法名字不发请求。
        let http = MockHttp::new(vec![]);
        let err = lookup_official_profile(&http, "ab").unwrap_err();
        assert!(err.contains("3 至 16"));
        assert!(http.log.borrow().is_empty());
        assert!(!valid_player_name("星星"));
        assert!(valid_player_name("Steve_123"));
        // 档案缺皮肤 / 缺 id。
        let http = MockHttp::new(vec![
            ok(200, "{\"id\":\"0123456789abcdef0123456789abcdef\",\"name\":\"TKZC208\"}"),
            ok(204, ""),
        ]);
        assert!(lookup_official_profile(&http, "TKZC208").unwrap_err().contains("尚未设置皮肤"));
        let http = MockHttp::new(vec![ok(200, "{\"name\":\"TKZC208\"}")]);
        assert!(lookup_official_profile(&http, "TKZC208").unwrap_err().contains("id"));
    }

    fn two_entries() -> HashMap<String, SkinEntry> {
        let mut map = HashMap::new();
        let mut slim = entry();
        slim.name = "细臂".to_string();
        map.insert(normalize_uuid(&slim.uuid), slim.clone());
        let mut wide = SkinEntry {
            uuid: "fedcba9876543210fedcba9876543210".to_string(),
            name: "Wide".to_string(),
            variant: Variant::Classic,
            png: skin_png(64, 32),
        };
        wide.variant = Variant::Classic;
        map.insert(normalize_uuid(&wide.uuid), wide);
        map
    }

    fn body_of(response: &[u8]) -> &[u8] {
        let at = response
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("响应里应有空行");
        &response[at + 4..]
    }

    #[test]
    fn a_profile_request_returns_unsigned_textures_for_the_same_png() {
        let entries = two_entries();
        let base = "http://127.0.0.1:45678";
        let request = b"GET /session/minecraft/profile/01234567-89AB-CDEF-0123-456789ABCDEF?unsigned=false HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
        let response = respond(&entries, base, request);
        let head = String::from_utf8_lossy(&response);
        assert!(head.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(!head.contains("signature"));
        let body = String::from_utf8(body_of(&response).to_vec()).unwrap();
        let root = json::parse(&body).unwrap();
        assert_eq!(root.get("id").and_then(Json::as_str), Some("0123456789abcdef0123456789abcdef"));
        assert_eq!(root.get("name").and_then(Json::as_str), Some("细臂"));
        let properties = root.get("properties").and_then(Json::as_array).unwrap();
        assert_eq!(properties.len(), 1);
        assert_eq!(properties[0].get("name").and_then(Json::as_str), Some("textures"));
        let encoded = properties[0].get("value").and_then(Json::as_str).unwrap();
        let decoded = crate::skin::base64_decode(encoded).unwrap();
        let textures = json::parse(&String::from_utf8(decoded).unwrap()).unwrap();
        let skin = textures.get("textures").unwrap().get("SKIN").unwrap();
        let url = skin.get("url").and_then(Json::as_str).unwrap();
        assert_eq!(url, "http://127.0.0.1:45678/skin/0123456789abcdef0123456789abcdef.png");
        assert_eq!(
            skin.get("metadata").and_then(|m| m.get("model")).and_then(Json::as_str),
            Some("slim")
        );

        // 按返回的地址去取贴图，拿到的字节与存进去的原图一致。
        let path = url.strip_prefix(base).unwrap();
        let png_response = respond(&entries, base, format!("GET {} HTTP/1.1\r\n\r\n", path).as_bytes());
        assert!(String::from_utf8_lossy(&png_response).starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(String::from_utf8_lossy(&png_response).contains("Content-Type: image/png"));
        assert_eq!(body_of(&png_response), entries[&normalize_uuid(&entry().uuid)].png.as_slice());
        // 贴图路径不带 uuid 的尾部 ".png" 也算同一张。
        let alt = respond(&entries, base, b"GET /skin/0123456789abcdef0123456789abcdef.png HTTP/1.1\r\n\r\n");
        assert_eq!(body_of(&alt), entries[&normalize_uuid(&entry().uuid)].png.as_slice());
    }

    #[test]
    fn wide_skins_have_no_slim_metadata_and_unknown_requests_are_quiet() {
        let entries = two_entries();
        let base = "http://127.0.0.1:1";
        let wide = respond(&entries, base, b"GET /session/minecraft/profile/fedcba9876543210fedcba9876543210 HTTP/1.1\r\n\r\n");
        let body = String::from_utf8(body_of(&wide).to_vec()).unwrap();
        let root = json::parse(&body).unwrap();
        let encoded = root.get("properties").unwrap().as_array().unwrap()[0]
            .get("value")
            .and_then(Json::as_str)
            .unwrap();
        let decoded = crate::skin::base64_decode(encoded).unwrap();
        let textures = json::parse(&String::from_utf8(decoded).unwrap()).unwrap();
        let skin = textures.get("textures").unwrap().get("SKIN").unwrap();
        assert!(skin.get("metadata").is_none());

        let unknown = respond(&entries, base, b"GET /session/minecraft/profile/00000000000000000000000000000000?unsigned=false HTTP/1.1\r\n\r\n");
        assert!(String::from_utf8_lossy(&unknown).starts_with("HTTP/1.1 204 No Content\r\n"));
        assert!(body_of(&unknown).is_empty());

        let post = respond(&entries, base, b"POST /session/minecraft/profile/x HTTP/1.1\r\n\r\n");
        assert!(String::from_utf8_lossy(&post).starts_with("HTTP/1.1 405"));
        let other = respond(&entries, base, b"GET /hello HTTP/1.1\r\n\r\n");
        assert!(String::from_utf8_lossy(&other).starts_with("HTTP/1.1 404"));
        let missing_png = respond(&entries, base, b"GET /skin/00000000000000000000000000000000.png HTTP/1.1\r\n\r\n");
        assert!(String::from_utf8_lossy(&missing_png).starts_with("HTTP/1.1 404"));
        let junk = respond(&entries, base, b"");
        assert!(String::from_utf8_lossy(&junk).starts_with("HTTP/1.1 400"));
    }

    fn endpoint_keys(discovery: &Json, name: &str) -> Vec<String> {
        discovery
            .get(name)
            .unwrap_or_else(|| panic!("缺少服务 {}", name))
            .get("endpoints")
            .unwrap_or_else(|| panic!("{} 下缺少 endpoints 包装", name))
            .as_object()
            .unwrap_or_else(|| panic!("{}.endpoints 应为对象", name))
            .iter()
            .map(|(key, _)| key.clone())
            .collect()
    }

    fn endpoint_uri(discovery: &Json, name: &str, key: &str) -> String {
        discovery
            .get(name)
            .unwrap()
            .get("endpoints")
            .unwrap()
            .get(key)
            .unwrap_or_else(|| panic!("缺少端点 {}.{}", name, key))
            .get("uri")
            .and_then(Json::as_str)
            .unwrap_or_else(|| panic!("{}.{} 缺少 uri", name, key))
            .to_string()
    }

    /// 26.3 客户端按 `discovery.getEndpoint(service, key)` 取端点：服务对象
    /// 下面必须包一层 `endpoints`，否则解析出 null（实机在
    /// `MinecraftServicesDiscoveryService` 抛 NPE，游戏启动十余秒即崩溃）。
    /// 只有 `session.getProfileById` 与 `profiles.getTexture` 的本地前缀指向本机。
    #[test]
    fn the_discovery_document_matches_the_authlib_endpoints_schema_and_only_overrides_local_routes() {
        let base = "http://127.0.0.1:9999";
        let doc = json::parse(&discovery_document(base)).unwrap();
        // 顶层三件套。
        assert_eq!(doc.get("environment").and_then(Json::as_str), Some("prod"));
        assert_eq!(doc.get("product").and_then(Json::as_str), Some("minecraft"));
        let discovery = doc.get("discovery").unwrap();
        assert_eq!(
            discovery.get("product").and_then(Json::as_str),
            Some("minecraft")
        );

        // 五个服务各自只有 endpoints 一个字段，且 endpoints 非空；
        // 端点是「服务.endpoints.键」的形状，旧版直接挂在服务下的写法已不存在。
        let services = ["authentication", "session", "player", "profiles", "telemetry"];
        for name in services {
            let service = discovery
                .get(name)
                .unwrap_or_else(|| panic!("缺少服务 {}", name));
            let fields = service.as_object().unwrap();
            assert_eq!(
                fields.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
                vec!["endpoints"],
                "{} 下只应有 endpoints 一个字段",
                name
            );
            assert!(!endpoint_keys(discovery, name).is_empty(), "{} 的端点表为空", name);
        }
        assert!(
            discovery
                .get("profiles")
                .unwrap()
                .get("endpoints")
                .unwrap()
                .get("getTextures")
                .is_none(),
            "键名必须是 getTexture，不是 getTextures"
        );

        // authentication：两个端点都保持官方地址，不接管。
        let mut auth = endpoint_keys(discovery, "authentication");
        auth.sort();
        assert_eq!(auth, ["getPublicKeys", "loginXbox"]);
        assert_eq!(
            endpoint_uri(discovery, "authentication", "getPublicKeys"),
            "https://api.minecraftservices.com/publickeys"
        );
        assert_eq!(
            endpoint_uri(discovery, "authentication", "loginXbox"),
            "https://api.minecraftservices.com/authentication/login_with_xbox"
        );

        // session：只把 getProfileById 指向本机；verify 与 join 保持官方地址。
        let mut session = endpoint_keys(discovery, "session");
        session.sort();
        assert_eq!(session, ["getProfileById", "join", "verify"]);
        assert_eq!(
            endpoint_uri(discovery, "session", "getProfileById"),
            "http://127.0.0.1:9999/session/minecraft/profile/{profileId}"
        );
        assert_eq!(
            endpoint_uri(discovery, "session", "verify"),
            "https://sessionserver.mojang.com/session/minecraft/hasJoined"
        );
        assert_eq!(
            endpoint_uri(discovery, "session", "join"),
            "https://sessionserver.mojang.com/session/minecraft/join"
        );

        // player：八个端点齐全，全部官方地址（离线占位令牌换来的 401 由游戏吞掉）。
        let player_expected = [
            ("updatePresence", "https://api.minecraftservices.com/presence"),
            ("sendReport", "https://api.minecraftservices.com/player/report"),
            ("getAttributes", "https://api.minecraftservices.com/player/attributes"),
            ("getFriends", "https://api.minecraftservices.com/friends"),
            ("getCertificates", "https://api.minecraftservices.com/player/certificates"),
            ("updateAttributes", "https://api.minecraftservices.com/player/attributes"),
            ("updateFriends", "https://api.minecraftservices.com/friends"),
            ("getBlocklist", "https://api.minecraftservices.com/privacy/blocklist"),
        ];
        let mut player = endpoint_keys(discovery, "player");
        player.sort();
        let mut expected_player: Vec<&str> = player_expected.iter().map(|(key, _)| *key).collect();
        expected_player.sort();
        assert_eq!(player, expected_player);
        for (key, uri) in player_expected {
            assert_eq!(endpoint_uri(discovery, "player", key), uri, "player.{}", key);
        }

        // profiles：按名查与贴图白名单。validUris 在官方两条之外追加本地前缀。
        let mut profiles = endpoint_keys(discovery, "profiles");
        profiles.sort();
        assert_eq!(profiles, ["getByName", "getManyByName", "getTexture"]);
        assert_eq!(
            endpoint_uri(discovery, "profiles", "getManyByName"),
            "https://api.mojang.com/profiles/minecraft"
        );
        assert_eq!(
            endpoint_uri(discovery, "profiles", "getByName"),
            "https://api.mojang.com/users/profiles/minecraft/{name}"
        );
        let valid: Vec<&str> = discovery
            .get("profiles")
            .unwrap()
            .get("endpoints")
            .unwrap()
            .get("getTexture")
            .unwrap()
            .get("validUris")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap())
            .collect();
        assert_eq!(
            valid,
            vec![
                "https://textures.minecraft.net/texture/{textureId}",
                "http://textures.minecraft.net/texture/{textureId}",
                "http://127.0.0.1:9999/skin/{textureId}",
            ]
        );
        // 照 authlib `isAllowedTextureDomain` 的算法：把模板里的 {textureId}
        // 换成空串，再判断 url 是否以该前缀开头。
        let allowed = |url: &str| {
            valid
                .iter()
                .any(|pattern| url.starts_with(&pattern.replace("{textureId}", "")))
        };
        assert!(allowed("http://127.0.0.1:9999/skin/0123456789abcdef0123456789abcdef.png"));
        assert!(allowed("https://textures.minecraft.net/texture/abc"));
        assert!(allowed("http://textures.minecraft.net/texture/abc"));
        assert!(!allowed("https://evil.example/x.png"));
        assert!(!allowed("http://127.0.0.1:9999/other/0123456789abcdef0123456789abcdef.png"));

        // telemetry：唯一端点保持官方地址。
        assert_eq!(endpoint_keys(discovery, "telemetry"), ["sendEvents"]);
        assert_eq!(
            endpoint_uri(discovery, "telemetry", "sendEvents"),
            "https://api.minecraftservices.com/events"
        );

        // 除 session.getProfileById 外，没有任何带 uri 的端点指向本机，且都是 https。
        for name in services {
            for (key, value) in discovery
                .get(name)
                .unwrap()
                .get("endpoints")
                .unwrap()
                .as_object()
                .unwrap()
            {
                let Some(uri) = value.get("uri").and_then(Json::as_str) else {
                    continue;
                };
                if name == "session" && key == "getProfileById" {
                    continue;
                }
                assert!(!uri.contains("127.0.0.1"), "{}.{} 不应指向本机：{}", name, key, uri);
                assert!(uri.starts_with("https://"), "{}.{} 应为官方 https 地址：{}", name, key, uri);
            }
        }
    }

    #[test]
    fn base64_matches_the_standard_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        for bytes in [b"hello world".as_slice(), &[0u8, 255, 128, 1, 2, 3]] {
            assert_eq!(crate::skin::base64_decode(&base64_encode(bytes)).unwrap(), bytes);
        }
    }

    #[test]
    fn the_real_server_answers_over_a_loopback_socket_and_stops_cleanly() {
        let mut server = SkinServer::start(vec![entry()]).unwrap();
        let base = server.base_url();
        assert!(base.starts_with("http://127.0.0.1:"));
        let port = server.port();
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .write_all(b"GET /session/minecraft/profile/0123456789abcdef0123456789abcdef?unsigned=false HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        let text = String::from_utf8_lossy(&response);
        assert!(text.starts_with("HTTP/1.1 200 OK\r\n"), "{}", text);
        assert!(text.contains("\"name\":\"星星\""), "{}", text);
        server.stop();
    }

    fn send_raw(port: u16, request: &str) -> Vec<u8> {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        response
    }

    #[test]
    fn the_real_server_logs_every_request_and_still_answers_when_the_log_cannot_be_written() {
        let root = temp_dir("accesslog");
        let log = root.join("session.log");
        let mut server = SkinServer::start_logged(vec![entry()], Some(log.clone())).unwrap();
        let port = server.port();

        let discovery = send_raw(port, "GET /minecraft/client HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        assert!(String::from_utf8_lossy(&discovery).starts_with("HTTP/1.1 200 OK\r\n"));
        let body = String::from_utf8(body_of(&discovery).to_vec()).unwrap();
        let doc = json::parse(&body).unwrap();
        assert!(doc.get("discovery").unwrap().get("session").unwrap().get("endpoints").is_some());

        let profile = send_raw(
            port,
            "GET /session/minecraft/profile/0123456789abcdef0123456789abcdef?unsigned=false HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        );
        assert!(String::from_utf8_lossy(&profile).starts_with("HTTP/1.1 200 OK\r\n"));
        let skin = send_raw(
            port,
            "GET /skin/0123456789abcdef0123456789abcdef.png HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        );
        assert!(String::from_utf8_lossy(&skin).starts_with("HTTP/1.1 200 OK\r\n"));
        let unknown = send_raw(
            port,
            "GET /session/minecraft/profile/ffffffffffffffffffffffffffffffff HTTP/1.1\r\n\r\n",
        );
        assert!(String::from_utf8_lossy(&unknown).starts_with("HTTP/1.1 204 No Content\r\n"));
        let missing = send_raw(port, "GET /nope HTTP/1.1\r\n\r\n");
        assert!(String::from_utf8_lossy(&missing).starts_with("HTTP/1.1 404 Not Found\r\n"));

        // 日志在响应写出之前就已追加并关闭文件，收到响应后即可读。
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(text.contains("GET /minecraft/client -> 200"), "{}", text);
        assert!(
            text.contains(
                "GET /session/minecraft/profile/0123456789abcdef0123456789abcdef?unsigned=false -> 200"
            ),
            "{}",
            text
        );
        assert!(
            text.contains("GET /skin/0123456789abcdef0123456789abcdef.png -> 200"),
            "{}",
            text
        );
        assert!(
            text.contains(
                "GET /session/minecraft/profile/ffffffffffffffffffffffffffffffff -> 204"
            ),
            "{}",
            text
        );
        assert!(text.contains("GET /nope -> 404"), "{}", text);
        // 日志里只有方法、路径、状态码，不夹带请求头。
        assert!(!text.contains("Host:"), "{}", text);
        server.stop();

        // 请求行不完整时记 `-` 占位，状态码仍来自真实响应。
        let empty: HashMap<String, SkinEntry> = HashMap::new();
        let bad = b"GARBAGE\r\n\r\n";
        let bad_response = respond(&empty, "http://127.0.0.1:1", bad);
        assert_eq!(
            access_log_line(bad, &bad_response),
            Some("GARBAGE - -> 400".to_string())
        );

        // 日志路径是个目录（写不进去）：服务照常应答，不因日志失败而受影响。
        let blocked = root.join("log-is-a-directory");
        std::fs::create_dir_all(&blocked).unwrap();
        let mut server = SkinServer::start_logged(vec![entry()], Some(blocked)).unwrap();
        let response = send_raw(server.port(), "GET /minecraft/client HTTP/1.1\r\n\r\n");
        assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 200 OK\r\n"));
        server.stop();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn version_bands_cover_every_boundary() {
        // 1.15.2 及以下与认不出的版本不注入。
        assert_eq!(api_hosts_for("1.15.2"), None);
        assert_eq!(api_hosts_for("1.12.2"), None);
        assert_eq!(api_hosts_for("1.7.10"), None);
        assert_eq!(api_hosts_for("latest"), None);

        assert_eq!(api_hosts_for("1.16"), Some(ApiHosts::V1160));
        assert_eq!(api_hosts_for("1.16.3"), Some(ApiHosts::V1160));
        assert_eq!(api_hosts_for("1.16.4"), Some(ApiHosts::V1164));
        assert_eq!(api_hosts_for("1.16.5"), Some(ApiHosts::V1164));
        assert_eq!(api_hosts_for("1.19.2"), Some(ApiHosts::V1164));
        assert_eq!(api_hosts_for("1.20.1"), Some(ApiHosts::V1164));
        assert_eq!(api_hosts_for("1.20.2"), Some(ApiHosts::V1202));
        assert_eq!(api_hosts_for("1.20.3"), Some(ApiHosts::V1203));
        assert_eq!(api_hosts_for("1.21.8"), Some(ApiHosts::V1203));
        assert_eq!(api_hosts_for("1.21.9"), Some(ApiHosts::V1219));
        assert_eq!(api_hosts_for("1.21.10"), Some(ApiHosts::V1219));
        assert_eq!(api_hosts_for("26.2"), Some(ApiHosts::V1219));
        assert_eq!(api_hosts_for("26.2.1"), Some(ApiHosts::V1219));
        assert_eq!(api_hosts_for("26.3"), Some(ApiHosts::Discovery));
        assert_eq!(api_hosts_for("26.4.1"), Some(ApiHosts::Discovery));
        assert_eq!(api_hosts_for("26.4-snapshot-1"), Some(ApiHosts::Discovery));
    }

    #[test]
    fn supported_version_wording_is_1_16_plus_with_every_band_supported() {
        // 面板提示与启动日志共用这一句：界面只写简洁的「1.16+」，不再逐段列举。
        assert_eq!(SUPPORTED_VERSIONS, "1.16+");
        // 文案很短，但各版本段的代表版本仍必须由 api_hosts_for 判为受支持。
        for version in ["1.16", "1.21.8", "1.21.9", "26.2", "26.3"] {
            assert!(api_hosts_for(version).is_some(), "{} 应受支持", version);
        }
        // 1.15.2 及以下与认不出的版本号不支持。
        assert!(api_hosts_for("1.15.2").is_none());
        assert!(api_hosts_for("latest").is_none());
        // 文案里不出现逐段列表、旧的「26.x」或「及以上」口径。
        for old in ["1.21.8", "1.21.9", "26.2", "26.3", "26.x", "及以上"] {
            assert!(
                !SUPPORTED_VERSIONS.contains(old),
                "版本范围文案不应再出现 {}：{}",
                old,
                SUPPORTED_VERSIONS
            );
        }
    }

    #[test]
    fn every_band_gets_the_complete_set_of_host_properties() {
        let base = "http://127.0.0.1:40000/";
        let args = |version: &str| {
            api_host_args(version, base)
                .unwrap()
                .iter()
                .map(|a| a.trim_start_matches("-Dminecraft.api.").to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            args("1.16.3"),
            vec!["auth.host=http://127.0.0.1:40000", "account.host=http://127.0.0.1:40000", "session.host=http://127.0.0.1:40000"]
        );
        assert_eq!(
            args("1.16.4"),
            vec![
                "auth.host=http://127.0.0.1:40000",
                "account.host=http://127.0.0.1:40000",
                "session.host=http://127.0.0.1:40000",
                "services.host=http://127.0.0.1:40000"
            ]
        );
        assert_eq!(
            args("1.20.2"),
            vec![
                "account.host=http://127.0.0.1:40000",
                "session.host=http://127.0.0.1:40000",
                "services.host=http://127.0.0.1:40000"
            ]
        );
        assert_eq!(
            args("1.20.3"),
            vec!["session.host=http://127.0.0.1:40000", "services.host=http://127.0.0.1:40000"]
        );
        assert_eq!(
            args("1.21.9"),
            vec![
                "session.host=http://127.0.0.1:40000",
                "services.host=http://127.0.0.1:40000",
                "profiles.host=http://127.0.0.1:40000"
            ]
        );
        assert_eq!(
            args("26.3"),
            vec!["discovery.host=http://127.0.0.1:40000/minecraft/client"]
        );
        assert_eq!(api_host_args("1.19.2", base).unwrap().len(), 4);
        assert_eq!(api_host_args("1.15.2", base), None);
    }

    #[test]
    fn a_snapshot_round_trips_and_missing_pictures_are_skipped() {
        let root = temp_dir("snapshot");
        let png_file = root.join("skin.png");
        let png = skin_png(64, 64);
        std::fs::write(&png_file, &png).unwrap();
        let snapshot = root.join("session.json");
        write_snapshot(&snapshot, "0123456789ABCDEF0123456789ABCDEF", "星星", Variant::Slim, &png_file).unwrap();
        let entries = read_snapshot(&snapshot).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].uuid, "0123456789abcdef0123456789abcdef");
        assert_eq!(entries[0].name, "星星");
        assert_eq!(entries[0].variant, Variant::Slim);
        assert_eq!(entries[0].png, png);

        std::fs::remove_file(&png_file).unwrap();
        assert!(read_snapshot(&snapshot).is_err());
        std::fs::write(&snapshot, "not json").unwrap();
        assert!(read_snapshot(&snapshot).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_helper_entry_only_answers_to_its_own_flag() {
        assert_eq!(helper_main(&[]), None);
        assert_eq!(helper_main(&["--other".to_string()]), None);
        // 缺参数时直接给退出码，不会去开窗口或panic。
        assert_eq!(helper_main(&[HELPER_FLAG.to_string()]), Some(2));
    }

    #[test]
    fn liveness_reports_this_process_alive_and_an_exited_child_dead() {
        assert!(process_alive(std::process::id()));
        #[cfg(windows)]
        let mut child = std::process::Command::new("cmd")
            .args(["/C", "exit", "0"])
            .spawn()
            .unwrap();
        #[cfg(not(windows))]
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        let _ = child.wait();
        assert!(!process_alive(pid));
        assert!(!process_alive(0));
    }
}
