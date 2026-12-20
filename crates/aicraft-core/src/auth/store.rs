//! 登录状态持久化。
//!
//! 位置：`<数据目录>/accounts.json`（默认在启动器 exe 旁的 `AICraftData` 里，
//! 与设置、日志同一个目录；写不进去才退到 `%APPDATA%\aicraft`）。
//! 进程重启后，启动器在这里找回账号，用 refresh token 续期，
//! 用户就不用每次都重新登。
//!
//! 关于**存储形态**：文件是封包的（见 [`crate::seal`]）——`machine.key` 里的
//! 种子和本机指纹（MachineGuid + 计算机名 + 用户目录）混成一把钥匙，
//! 明文再和 16 字节 nonce 一起过 HMAC-SHA256 的密钥流。拷到别的电脑上解不开，
//! 同一个 Windows 用户下的程序也拿不到明文里的 refresh token。
//!
//! 它的边界要说清楚：这挡的是「文件被拷走」，不是「本机被攻破」——
//! 同一个用户下能读到 `machine.key` 的程序，照样能算出同一把钥匙。

use std::path::{Path, PathBuf};

use crate::json::{self, Json};
use crate::launch::Account;

use super::json_escape;
use super::msa::MsaTokens;
use super::{AuthError, AuthErrorKind, Http, MinecraftAccount};

/// 文件格式版本。将来加字段/换加密方式时用它判断。
pub const STORE_VERSION: u32 = 1;

/// 判「过期」时留的余量（秒）。
///
/// 从 60 秒提到 5 分钟：令牌交接、写盘、起 JVM 都要时间，一分钟的余量
/// 在一台跑着别的游戏的机器上很容易被吃掉，结果就是「刚续完又判过期」。
pub const RENEW_MARGIN_SECS: u64 = 300;

/// 离过期还有这么久就先续上（秒）。
///
/// 令牌本身是 24 小时，这里提前**两小时**续：一次完整安装可能十几分钟，
/// 玩一整晚、中途换服务器、或者机器睡眠醒来，都能被这两小时盖住。
/// 代价只是每天多一次五跳请求，比「进服才发现令牌过期」便宜得多。
pub const RENEW_LEAD_SECS: u64 = 7200;

/// 一个已保存的账号。
///
/// `Debug` 手写：三个令牌字段都只打长度（见 [`crate::redact`]）。
/// [`AccountStore`] 仍然派生 `Debug` —— 它只装这些结构，逐个打印时用的
/// 是这里的实现，所以整份列表也不会漏。
#[derive(Clone, PartialEq)]
pub struct StoredAccount {
    /// 32 位无连字符 UUID，作为唯一键。
    pub uuid: String,
    /// 游戏内名字（即档案里的 `name`）。
    pub name: String,
    /// Minecraft 服务令牌，进游戏时用。
    pub access_token: String,
    /// 微软的 refresh token，用来在过期后续期；可能为空。
    pub refresh_token: Option<String>,
    /// Minecraft 令牌的过期时间（unix 秒）。
    pub expires_at: u64,
    /// 第三方登录的认证服务器根地址。
    ///
    /// 为 `Some` 时这是个皮肤站账号：启动要挂 authlib-injector，
    /// 续期也要回到这台服务器。`None` 是微软正版。
    pub api_root: Option<String>,
    /// 第三方登录的 clientToken（续期要与 accessToken 配对）。
    pub client_token: Option<String>,
    /// 是不是一个纯离线名字（没有令牌，也没有服务器）。
    ///
    /// 离线名字也进这个列表：玩家常常备着好几个名字来回用，
    /// 关掉启动器再打开不该只剩一个。
    pub offline: bool,
}

impl std::fmt::Debug for StoredAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredAccount")
            .field("uuid", &self.uuid)
            .field("name", &self.name)
            .field("access_token", &crate::redact::Masked(&self.access_token))
            .field(
                "refresh_token",
                &self.refresh_token.as_deref().map(crate::redact::mask),
            )
            .field("expires_at", &self.expires_at)
            .field("api_root", &self.api_root)
            .field(
                "client_token",
                &self.client_token.as_deref().map(crate::redact::mask),
            )
            .field("offline", &self.offline)
            .finish()
    }
}

impl StoredAccount {
    /// 从一次成功的登录结果生成记录。
    pub fn from_login(account: &MinecraftAccount, tokens: &MsaTokens) -> StoredAccount {
        StoredAccount {
            uuid: account.uuid.clone(),
            name: account.username.clone(),
            access_token: account.access_token.clone(),
            refresh_token: tokens.refresh_token.clone(),
            expires_at: account.expires_at,
            api_root: None,
            client_token: None,
            offline: false,
        }
    }

    /// 是否已经过期。
    ///
    /// 过期时间记的是 unix 秒，而 `0` 这个「没有过期时间」的约定只对
    /// **第三方/离线**账号成立（皮肤站的 Yggdrasil 令牌不给期限）。正版账号
    /// 一定有时限，`0` 只可能是没写进来的残值 —— 把它当成永不过期，等于
    /// 拿一个 24 小时的令牌一直用下去，进服时才被服务器判掉。
    pub fn is_expired(&self, now: u64) -> bool {
        if self.expires_at == 0 {
            // 只有「本来就不按时间判失效」的账号才放过
            return !self.is_third_party() && !self.offline;
        }
        now >= self.expires_at.saturating_sub(RENEW_MARGIN_SECS)
    }

    /// 要不要在启动前先续一次。
    ///
    /// 比 [`StoredAccount::is_expired`] 早一步：Minecraft 令牌 24 小时，
    /// 但一次完整安装（下清单、下资源、解压）可能十几分钟。等到「已经
    /// 过期」才续，玩家会先装完再被踢出去重来一遍。
    ///
    /// `expires_at == 0` 对正版账号是按「该续了」算的 —— 见
    /// [`StoredAccount::is_expired`] 里对 0 的说明。
    pub fn needs_renewal(&self, now: u64) -> bool {
        if !self.can_refresh() {
            return false;
        }
        if self.expires_at == 0 {
            return !self.is_third_party() && !self.offline;
        }
        now >= self.expires_at.saturating_sub(RENEW_LEAD_SECS)
    }

    /// 从一次第三方登录的结果生成记录。
    pub fn from_yggdrasil(session: &super::yggdrasil::Session) -> StoredAccount {
        StoredAccount {
            uuid: session.uuid.clone(),
            name: session.name.clone(),
            access_token: session.access_token.clone(),
            refresh_token: None,
            // Yggdrasil 的令牌通常不过期，用 0 表示「不按时间判失效」，
            // 真失效了（改密码、被封）会在续期时拿到明确错误。
            expires_at: 0,
            api_root: Some(session.api_root.clone()),
            client_token: Some(session.client_token.clone()),
            offline: false,
        }
    }

    /// 一个纯离线的名字。
    ///
    /// UUID 走 Mojang 的 offline 规则（由名字派生）：同一个名字每次算出来
    /// 都一样，所以重复添加不会堆出两条。
    pub fn offline(name: &str) -> StoredAccount {
        let name = name.trim().to_string();
        // 空名字不是「名字叫空」，是「没有身份」：游戏里会显示成一片空白，
        // 进服还会被服务器当成非法用户名踢掉。给它一个明确的默认名，
        // 玩家自己改就是 —— 比存下一条点不动的空记录好。
        let name = if name.is_empty() {
            "Steve".to_string()
        } else {
            name
        };
        StoredAccount {
            uuid: crate::launch::offline_uuid(&name),
            name,
            access_token: "0".repeat(32),
            refresh_token: None,
            expires_at: 0,
            api_root: None,
            client_token: None,
            offline: true,
        }
    }

    /// 是不是第三方（皮肤站）账号。
    pub fn is_third_party(&self) -> bool {
        self.api_root.is_some()
    }

    /// 列表里谁排在前面：正版在上，第三方居中，离线在下。
    ///
    /// 只按类型分组，组内保持加入的先后 —— 换个账号就把整张列表洗一遍，
    /// 眼睛每次都得重新找位置，比「最近的排最前」难用得多。
    pub fn rank(&self) -> u8 {
        if self.offline {
            2
        } else if self.is_third_party() {
            1
        } else {
            0
        }
    }

    /// 能否自动续期。离线名字没有令牌，也就没有续期这回事。
    pub fn can_refresh(&self) -> bool {
        if self.offline {
            return false;
        }
        self.refresh_token.is_some() || self.api_root.is_some()
    }

    /// 转成启动器认识的账户结构。
    ///
    /// 第三方账号的 `user_type` 是 `mojang`：authlib-injector 靠它接管
    /// 认证流程，写 `msa` 会被游戏按微软流程判成无效令牌。
    pub fn to_account(&self) -> Account {
        if self.offline {
            return Account::offline(&self.name);
        }
        match &self.api_root {
            Some(root) => Account {
                username: self.name.clone(),
                uuid: self.uuid.clone(),
                access_token: self.access_token.clone(),
                user_type: "mojang".to_string(),
                demo: false,
                api_root: Some(root.clone()),
            },
            None => Account {
                username: self.name.clone(),
                uuid: self.uuid.clone(),
                access_token: self.access_token.clone(),
                user_type: "msa".to_string(),
                demo: false,
                api_root: None,
            },
        }
    }

    /// 用一次新的登录结果覆盖令牌字段。
    ///
    /// 微软会轮换 refresh token：新响应里带就换新的，没带就保留旧的——
    /// 直接覆盖成 `None` 会让下次续期无路可走。
    pub fn update_from(&mut self, account: &MinecraftAccount, tokens: &MsaTokens) {
        self.name = account.username.clone();
        self.access_token = account.access_token.clone();
        self.expires_at = account.expires_at;
        if let Some(refresh) = &tokens.refresh_token {
            self.refresh_token = Some(refresh.clone());
        }
    }

    /// 用保存的 refresh token 续期，并把新令牌写回自己。
    ///
    /// 启动前调用：Minecraft 令牌只有 24 小时，过期后进服会被踢。
    /// 成功时返回续期后的账户，调用方记得把这条记录存回账号文件。
    pub fn refresh(
        &mut self,
        http: &dyn Http,
        client_id: &str,
    ) -> Result<MinecraftAccount, AuthError> {
        self.refresh_with(http, client_id, |_| {})
    }

    /// 同 [`StoredAccount::refresh`]，但每进一跳先报一声。
    ///
    /// 启动前续期要跨五跳、可能好几秒，界面拿这些阶段画一条进度条。
    ///
    /// **分两段**：先换微软令牌（[`StoredAccount::renew_tokens`]，调用方要
    /// 立刻存盘），再走 Xbox 那四跳（[`StoredAccount::finish_renewal`]）。
    /// 微软在这一步就把旧的 refresh token 作废了，合起来写的话，后面任何
    /// 一跳失败都会让新令牌落不了盘 —— 下次就成了「请重新登录」。
    pub fn refresh_with<F>(
        &mut self,
        http: &dyn Http,
        client_id: &str,
        mut on_phase: F,
    ) -> Result<MinecraftAccount, AuthError>
    where
        F: FnMut(super::LoginPhase),
    {
        let tokens = self.renew_tokens(http, client_id)?;
        self.finish_renewal(http, &tokens, &mut on_phase)
    }

    /// 续期的第一段：拿 refresh token 换一对新令牌，**立刻落回自己**。
    ///
    /// 微软的 refresh token 是一次性的：这一跳成功的一刻，旧的那个就作废
    /// 了。所以新令牌必须马上升级到内存里的这一条记录，并由调用方存盘；
    /// 否则后面万一断网，玩家手里就只剩一个已经失效的旧令牌。
    ///
    /// 但**只写 refresh token**。这一跳拿回来的是微软令牌，而记录里的
    /// `access_token` 存的是 Minecraft 令牌 —— 两码事。写进去的话，后面
    /// 四跳要是失败，文件里就留着一个微软令牌、配着旧的 `expires_at`：
    /// 手动刷新时旧令牌往往还有很久才过期，`is_expired` 和
    /// `needs_renewal` 都说不用管，启动直接拿它进游戏，一进就掉。
    pub fn renew_tokens(
        &mut self,
        http: &dyn Http,
        client_id: &str,
    ) -> Result<MsaTokens, AuthError> {
        let Some(refresh_token) = self.refresh_token.clone() else {
            return Err(AuthError::new(
                AuthErrorKind::InvalidGrant,
                "账号文件中没有 refresh token，需要重新登录",
                String::new(),
            ));
        };
        let tokens = super::msa::refresh(http, client_id, &refresh_token)?;
        // 只更新 refresh token：微软这一步给的是微软令牌，进不了游戏；
        // UUID 也还没核对，名字等档案回来再改。
        if let Some(refresh) = &tokens.refresh_token {
            self.refresh_token = Some(refresh.clone());
        }
        Ok(tokens)
    }

    /// 续期的第二段：拿新令牌走完 Xbox → Minecraft 四跳，核对 UUID 后落盘。
    ///
    /// 失败时记录里只多了一个新 refresh token —— 那是第一段该留下的东西，
    /// 下次续期有它才走得下去。Minecraft 令牌还是原来那个，配着原来的
    /// 过期时间，不会凭空变新。
    pub fn finish_renewal<F>(
        &mut self,
        http: &dyn Http,
        tokens: &MsaTokens,
        mut on_phase: F,
    ) -> Result<MinecraftAccount, AuthError>
    where
        F: FnMut(super::LoginPhase),
    {
        let account = super::complete_login_with(http, tokens, &mut on_phase)?;
        // 同一个微软账号的 UUID 不该变。变了说明这条记录和令牌对不上了
        // （多半是玩家在别处换了号），再写下去就是把 A 的令牌存进 B 的条目。
        if !account.uuid.is_empty() && !self.uuid.is_empty() && account.uuid != self.uuid {
            return Err(AuthError::new(
                AuthErrorKind::Protocol,
                format!(
                    "续期返回的账号为 {}（{}），不是这条记录原来的 {}；本次未写回。",
                    account.username, account.uuid, self.uuid
                ),
                String::new(),
            ));
        }
        self.update_from(&account, tokens);
        Ok(account)
    }

    /// 不管这条记录是正版还是第三方，都给它续一次期。
    ///
    /// 界面上的「刷新」按钮按的是同一个键，可两条路完全不同：微软那边
    /// 换 refresh token 还要过 Xbox 四跳，皮肤站只要拿 accessToken 找回
    /// 自己。分成两个函数由调用方判断的话，每多一个入口就多一处要记得
    /// 分支——所以在这儿收口一次。
    ///
    /// 续完把新的令牌写回自己，调用方负责存回账号文件。
    pub fn refresh_any(&mut self, http: &dyn Http, client_id: &str) -> Result<(), AuthError> {
        match self.api_root.clone() {
            Some(root) => {
                let access = self.access_token.clone();
                let client = self.client_token.clone().unwrap_or_default();
                let session = super::yggdrasil::refresh(http, &root, &access, &client)?;
                self.update_from_yggdrasil(&session);
                Ok(())
            }
            None => {
                self.refresh(http, client_id)?;
                Ok(())
            }
        }
    }

    /// 用一次第三方续期的结果覆盖令牌字段。
    ///
    /// 皮肤站的续期会换掉 accessToken，name 也可能被改过（玩家在站上
    /// 改了名），uuid 不会变——所以这里不碰 uuid，只跟新名字和令牌。
    pub fn update_from_yggdrasil(&mut self, session: &super::yggdrasil::Session) {
        self.name = session.name.clone();
        self.access_token = session.access_token.clone();
        self.client_token = Some(session.client_token.clone());
        // Yggdrasil 侧不给我们过期时间，0 表示「不按时间判失效」。
        self.expires_at = 0;
    }
}

/// 账号列表，按账号类型分组：正版在上，第三方居中，离线在下。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AccountStore {
    pub accounts: Vec<StoredAccount>,
    /// 上次用的是哪个账号（UUID）。空串表示没记过，按列表第一条算。
    ///
    /// 放在账号文件里而不是设置文件里：账号的事全放一处，
    /// 删账号时不会在别处留下一个指向不存在 UUID 的指针。
    pub last_uuid: String,
}

impl AccountStore {
    /// 读取账号文件。
    ///
    /// 文件不存在、内容坏掉都返回错误，由调用方决定是「当作空列表」
    /// 还是提示用户；这里不替调用方静默吞掉损坏的文件。
    ///
    /// 凭证是绑机器的（见 [`crate::seal`]）：换台电脑拷过来会解不开，
    /// 这时返回的错误里会写清楚「不是这台电脑」，而不是含糊的「格式错误」。
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("读取 {} 失败：{}", path.display(), e))?;
        let plain = if crate::seal::looks_plain(&text) {
            // 老版本写的明文：照读，下次保存时自动变成封包
            text
        } else {
            unseal_any_key(&text, path)?
        };
        Self::from_json(&plain)
    }

    /// 读取，读不开就报错 —— 给「读→改→写」这条路用。
    ///
    /// [`AccountStore::load_or_default`] 是给**界面**用的：它把「读不开」
    /// 退化成空列表，让启动器总能起来。可这条退路一旦接到写回上就变了味：
    /// 杀毒软件把文件占住几百毫秒、磁盘正好抖一下，读到的就是空列表，
    /// 改完一存，磁盘上那份真账号就没了。
    ///
    /// 所以写路径上一律走这里：文件在、读不开，就带着原因停下，不猜。
    pub fn load_strict(path: &Path) -> Result<Self, String> {
        if !exists_as_file(path)? {
            return Ok(AccountStore::default());
        }
        Self::load(path)
    }

    /// 读取；文件还不存在就当作空列表。
    ///
    /// 文件在、却读不开时**先把原件备份一份再返回空列表**。返回空列表是给
    /// 调用方的体面：启动器总得能起来。但紧接着任何一次 `save` 都会用空列表
    /// 覆盖掉那份文件，所以备份不是可选项，是这件事唯一的安全网。
    ///
    /// 备份也失败时（磁盘满、权限不足）才真正退化成「只能靠日志追查」。
    ///
    /// 但只备份不挪开是个死胡同：原件还在原地，下一次保存又会被
    /// [`is_unreadable_nonempty`] 那道守卫顶回来，玩家永远存不进新账号。
    /// 所以「读得出来、只是解不开」的文件会被挪到备份的位置，从空列表重新开始。
    pub fn load_or_default(path: &Path) -> Self {
        let present = match exists_as_file(path) {
            Ok(present) => present,
            Err(message) => {
                // 连「在不在」都问不出来，按读不开处理 —— 这种情况多半是文件正被
                // 别人占着，原件不能动，只能先备份。
                quarantine_unreadable(path, &message);
                return AccountStore::default();
            }
        };
        if !present {
            return AccountStore::default();
        }
        match Self::load(path) {
            Ok(store) => store,
            Err(message) => {
                quarantine_unreadable(path, &message);
                AccountStore::default()
            }
        }
    }

    pub fn from_json(text: &str) -> Result<Self, String> {
        let value = json::parse(text).map_err(|e| format!("账号文件不是合法 JSON：{}", e))?;
        // 版本号必须认得：将来的文件可能换了加密方式或字段含义，拿现在这套
        // 去读会「读成功、理解错」，比直接报错更糟。缺失按第 1 版算 ——
        // 早期文件本来就没写这个键。
        match value.get("version").and_then(|v| v.as_i64()) {
            None => {}
            Some(v) if v == i64::from(STORE_VERSION) => {}
            Some(v) if v > i64::from(STORE_VERSION) => {
                return Err(format!(
                    "该账号文件由更新版本的启动器写入（文件版本 {}，当前版本仅支持至 {}），请换回新版启动器后打开。",
                    v, STORE_VERSION
                ));
            }
            Some(v) => {
                return Err(format!("无法识别账号文件的版本号（{}）", v));
            }
        }
        let items = value
            .get("accounts")
            .and_then(|v| v.as_array())
            .ok_or_else(|| "账号文件中缺少 accounts 数组".to_string())?;

        let mut accounts = Vec::with_capacity(items.len());
        for item in items {
            accounts.push(StoredAccount {
                uuid: str_field(item, "uuid")?,
                name: str_field(item, "name")?,
                access_token: str_field(item, "access_token")?,
                refresh_token: item
                    .get("refresh_token")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                expires_at: expires_at_field(item),
                api_root: match item
                    .get("api_root")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                {
                    // 文件是可以手改的，改坏了不该让启动器照着去连一个明文地址：
                    // 令牌会顺着这条路走出去。认不出的地址就当这条记录没有
                    // 第三方地址（退化成一条正版样子的记录），不去猜。
                    Some(root) => super::yggdrasil::normalize_api_root(root).ok(),
                    None => None,
                },
                client_token: item
                    .get("client_token")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string()),
                offline: item
                    .get("offline")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            });
        }

        let last_uuid = value
            .get("last_uuid")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let mut store = AccountStore {
            accounts,
            last_uuid,
        };
        // 老文件是按「最近使用」存的，读进来先归一次位。
        store.arrange();
        Ok(store)
    }

    pub fn to_json(&self) -> String {
        let mut out = String::from("{\"version\":");
        out.push_str(&STORE_VERSION.to_string());
        if !self.last_uuid.is_empty() {
            out.push_str(",\"last_uuid\":\"");
            out.push_str(&json_escape(&self.last_uuid));
            out.push('"');
        }
        out.push_str(",\"accounts\":[");
        for (index, account) in self.accounts.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            out.push_str("{\"uuid\":\"");
            out.push_str(&json_escape(&account.uuid));
            out.push_str("\",\"name\":\"");
            out.push_str(&json_escape(&account.name));
            out.push_str("\",\"access_token\":\"");
            out.push_str(&json_escape(&account.access_token));
            out.push('"');
            if let Some(refresh) = &account.refresh_token {
                out.push_str(",\"refresh_token\":\"");
                out.push_str(&json_escape(refresh));
                out.push('"');
            }
            out.push_str(",\"expires_at\":");
            out.push_str(&account.expires_at.to_string());
            if let Some(root) = &account.api_root {
                out.push_str(",\"api_root\":\"");
                out.push_str(&json_escape(root));
                out.push('"');
            }
            if let Some(token) = &account.client_token {
                out.push_str(",\"client_token\":\"");
                out.push_str(&json_escape(token));
                out.push('"');
            }
            // 只有真离线才写这个键：正版/第三方那两条不必带一串 false
            if account.offline {
                out.push_str(",\"offline\":true");
            }
            out.push('}');
        }
        out.push_str("]}");
        out
    }

    /// 保存到磁盘：先写临时文件再改名，避免中途断电留下半个 JSON。
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("创建目录 {} 失败：{}", parent.display(), e))?;
        }

        // 空列表盖在一份「读不开、但确实有内容」的文件上，等于一次性抹掉
        // 全部账号。`load_or_default` 已经会先备份一份，但更稳的是干脆别写：
        // 玩家看到一句「读不开」比丢掉几十个账号好受得多。
        if self.accounts.is_empty() && is_unreadable_nonempty(path) {
            return Err(format!(
                "{} 中有内容但无法读取。为避免整体覆盖，本次没有写入；请先确认该文件可以正常读取后重试。",
                path.display()
            ));
        }

        let key = key_for_write(path)?;
        let sealed = crate::seal::seal(&self.to_json(), &key);

        // 临时名带上 pid：双开时两个实例各写各的临时文件，不会互相踩。
        // 固定名曾让后写的一方把先写的临时文件覆盖成半个 JSON，再拿去 rename。
        let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
        // 先 `sync_all` 再改名：只 write 的话，掉电后可能留下一个「名字对、
        // 内容是空的」账号文件 —— 那比旧文件还在更糟，因为没人会想到去查它。
        let written = std::fs::File::create(&tmp).and_then(|mut file| {
            use std::io::Write;
            file.write_all(sealed.as_bytes())?;
            file.sync_all()
        });
        if let Err(e) = written {
            // 临时文件不能留着：它会一直躺在数据目录里，下次读的时候又
            // 多一份看不懂的东西。
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("写入 {} 失败：{}", tmp.display(), e));
        }
        std::fs::rename(&tmp, path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("替换 {} 失败：{}", path.display(), e)
        })
    }

    /// 插入或更新一个账号。
    ///
    /// 同一个 UUID 视为同一个账号：换 token 时原地更新，不堆重复项。
    /// 位置不动 —— 新账号按类型落到它那一组的末尾，已有的账号留在原地。
    pub fn upsert(&mut self, account: StoredAccount) {
        self.last_uuid = account.uuid.clone();
        // 已有就原地替换：续期只是换了 token，卡片不该因此跳位置。
        if let Some(slot) = self.accounts.iter_mut().find(|a| a.uuid == account.uuid) {
            *slot = account;
            return;
        }
        self.accounts.push(account);
        self.arrange();
    }

    /// 把列表按「正版 / 第三方 / 离线」归位。组内顺序不动（稳定排序）。
    pub fn arrange(&mut self) {
        self.accounts.sort_by_key(|account| account.rank());
    }

    /// 当前该用哪个账号。
    ///
    /// 记着的那个找不到（被删了、文件被手改过）就退回列表第一条，
    /// 而不是报错——玩家想要的只是「能玩」，不是一份诊断报告。
    pub fn current(&self) -> Option<&StoredAccount> {
        if !self.last_uuid.is_empty() {
            if let Some(found) = self.find(&self.last_uuid) {
                return Some(found);
            }
        }
        self.accounts.first()
    }

    /// 切到某个账号：只记下来，不动列表顺序。
    pub fn select(&mut self, uuid: &str) -> bool {
        if !self.accounts.iter().any(|a| a.uuid == uuid) {
            return false;
        }
        self.last_uuid = uuid.to_string();
        true
    }

    pub fn find(&self, uuid: &str) -> Option<&StoredAccount> {
        self.accounts.iter().find(|a| a.uuid == uuid)
    }

    pub fn remove(&mut self, uuid: &str) -> bool {
        let before = self.accounts.len();
        self.accounts.retain(|a| a.uuid != uuid);
        let removed = before != self.accounts.len();
        if removed && self.last_uuid == uuid {
            // 删掉的正是上次用的那个：让 current() 自然回退到剩下的第一条
            self.last_uuid.clear();
        }
        self.arrange();
        removed
    }
}

/// 续期失败的两种来源：登录本身，还是账号文件读写。
///
/// 分开是为了让界面能给出对的话：登录失败要讲「为什么会掉线」（`describe_auth_error`），
/// 存盘失败要讲「改是改好了，只是没存下来」。混成一句字符串就分不清了。
#[derive(Clone, PartialEq)]
pub enum RenewError {
    /// 微软或皮肤站那边拒绝了。
    Auth(AuthError),
    /// 账号文件读写失败（锁等不到、磁盘满、文件读不开）。
    Store(String),
}

impl std::fmt::Display for RenewError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RenewError::Auth(e) => f.write_str(&e.detail),
            RenewError::Store(message) => f.write_str(message),
        }
    }
}

impl std::fmt::Debug for RenewError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RenewError::Auth(e) => f.debug_tuple("Auth").field(e).finish(),
            RenewError::Store(message) => f.debug_tuple("Store").field(message).finish(),
        }
    }
}

impl From<AuthError> for RenewError {
    fn from(error: AuthError) -> Self {
        RenewError::Auth(error)
    }
}

/// 给某个账号续一次期：**拿锁、读、改、写全在这一次里完成**。
///
/// 界面按「刷新」、启动前校准、CLI 启动前解析账号，三处走的都是这一条路。
/// 收口在这里的理由有三个：
///
/// 1. 锁要罩住整段「读→改→写」，分散在调用方就等于没锁；
/// 2. 微软的 refresh token 是一次性的，换到新令牌必须立刻存盘，
///    不能等后面 Xbox 四跳也跑完（见 [`StoredAccount::renew_tokens`]）；
/// 3. 成功之后要把整条记录还给调用方，界面拿它刷名字和令牌。
pub fn renew_in_place<F>(
    path: &Path,
    uuid: &str,
    http: &dyn Http,
    client_id: &str,
    force: bool,
    mut on_phase: F,
) -> Result<StoredAccount, RenewError>
where
    F: FnMut(super::LoginPhase),
{
    // 等锁要按「续期」的量级来：对方可能正抱着锁跨五跳网络。
    let lock =
        match FileLock::acquire_for(path, std::time::Duration::from_millis(LOCK_RENEW_WAIT_MS)) {
            Ok(lock) => lock,
            // 等不到锁先别急着报错：抱着锁的那位多半**正在续同一个账号**。
            // 读一遍，要是它已经续好了，这一趟本来就不必再来一次。
            Err(waited) => {
                return match renewed_by_someone_else(path, uuid) {
                    Some(account) => Ok(account),
                    None => Err(RenewError::Store(waited)),
                };
            }
        };
    let mut saved = AccountStore::load_strict(path).map_err(RenewError::Store)?;
    let index = saved
        .accounts
        .iter()
        .position(|a| a.uuid == uuid)
        .ok_or_else(|| RenewError::Store("该账号已不在列表中。".to_string()))?;

    // 拿到锁之后再看一眼：等锁的那段时间里，抱着锁的那位很可能刚续完。
    //
    // 不看的话，同一个账号会被连续续两次 —— 而微软的 refresh token 是
    // 一次性的，第二次用的是第一趟已经作废的那个，不但白跑五跳网络，
    // 还容易撞上频率限制。界面上的「刷新」按钮走 force，它就是要再续一次。
    if !saved.accounts[index].needs_renewal(now_unix()) && !force {
        return Ok(saved.accounts[index].clone());
    }

    // 第三方皮肤站：一步换完，没有「换到一半」的窗口
    if saved.accounts[index].api_root.is_some() {
        saved.accounts[index].refresh_any(http, client_id)?;
        saved.save(path).map_err(RenewError::Store)?;
        return Ok(saved.accounts[index].clone());
    }

    // 正版：先换令牌并立刻落盘，再走 Xbox 那四跳
    let tokens = saved.accounts[index].renew_tokens(http, client_id)?;
    save_rotated(path, &saved)?;

    // 每跳之前敲一下锁：这四跳是网络活，慢起来能把「锁还活着」这件事
    // 拖过判废线。丢锁也照样走完 —— 令牌已经换掉了，不写回去只会更糟。
    let mut beat = |phase| {
        lock.touch();
        on_phase(phase);
    };
    saved.accounts[index].finish_renewal(http, &tokens, &mut beat)?;
    save_finished(&lock, path, &saved)?;
    Ok(saved.accounts[index].clone())
}

/// 等锁没等到时看一眼：是不是别人已经替这个账号续好了。
///
/// 返回 `Some` 表示账号文件里这条记录的令牌**刚续过、还没到该续的时候**，
/// 拿着直接用就行 —— 玩家那边就是「刷新了一下，很快」。
fn renewed_by_someone_else(path: &Path, uuid: &str) -> Option<StoredAccount> {
    let fresh = AccountStore::load_or_default(path);
    fresh
        .accounts
        .iter()
        .find(|a| a.uuid == uuid)
        .filter(|a| !a.needs_renewal(now_unix()))
        .cloned()
}

/// 第一段落盘：换到的 refresh token 必须写下去，**这里不核对锁**。
///
/// 走到这一步的时候，旧的 refresh token 已经被微软作废了。要是因为「锁可能
/// 已经不是自己的」就不写，玩家手里那个新令牌就只活在内存里，进程一退就没了，
/// 下次只能重新登录 —— 这正是分两段要避免的事。
///
/// 抢走锁的那位读到的是**旧的**令牌，它那一趟必然在微软那边失败、也不会写，
/// 所以这一笔下去盖不掉谁的好东西。
fn save_rotated(path: &Path, saved: &AccountStore) -> Result<(), RenewError> {
    saved
        .save(path)
        .map_err(|e| RenewError::Store(format!("已获取新令牌，但未能保存：{}", e)))
}

/// 第二段落盘：先核对锁还是自己的，丢了就报错不写。
///
/// 这时候手里这份列表是**几十秒前读的**。锁要是在这期间被判废、被另一个
/// 启动器收走，对方多半已经把同一个账号续好、写进去了；再拿旧的写回去，
/// 就把对方刚续好的令牌盖掉 —— 正是这把锁要防的丢更新。宁可让玩家再点
/// 一次刷新，也不要悄悄写坏。
fn save_finished(lock: &FileLock, path: &Path, saved: &AccountStore) -> Result<(), RenewError> {
    if !lock.touch() {
        return Err(RenewError::Store(
            "账号文件刚被另一个启动器实例接管，本次未写回；请再次点击刷新。".to_string(),
        ));
    }
    saved.save(path).map_err(RenewError::Store)
}
/// 账号文件的写锁：同一时间只让一个进程做「读→改→写」。
///
/// 没有它的时候，界面和一个正在启动的 CLI 会各读一份、各改一处、各写一次，
/// 后写的赢 —— 输掉的那边改的东西（刚续好的令牌、刚加进去的账号）凭空消失。
///
/// 锁本身是一个 `<文件名>.lock` 的旁路文件，用 `create_new` 抢占。
/// 等不到就报错，不硬闯：宁可让玩家再点一次，也不要悄悄覆盖。
pub struct FileLock {
    path: PathBuf,
    /// 这一把锁的身份证。写进锁文件，`touch` 和 `Drop` 都要先核对它。
    token: String,
}

/// 抢锁最长等多久。账号文件很小，正常情况下几毫秒就换手了。
///
/// 这个值是给 [`update`] 那种「读一下改一下写回去」的短活用的 —— 它跑在
/// 界面线程上，等太久就是卡界面。
const LOCK_WAIT_MS: u64 = 3000;

/// 续期等锁最多等多久。
///
/// 续期要跨五跳网络，前一个进程可能正抱着锁跑好几十秒。3 秒肯定不够，
/// CLI 会直接报「正被另一个启动器使用」把玩家挡在门外。等不到也不要紧：
/// [`renew_in_place`] 会再读一遍账号文件，对方要是已经续好了就直接用。
const LOCK_RENEW_WAIT_MS: u64 = 60_000;

/// 「收尸票」放太久就当成收尸的人也被强杀了。收一把锁是毫秒级的事。
const REAP_TICKET_SECS: u64 = 30;

/// 锁文件活过这么久就当成「上次的进程被强杀了」，可以抢过来。
///
/// 这个数必须**大于两次「敲锁」之间最长的那一段**，否则活人手里的锁会被
/// 当成遗物抢走。续期要跨五跳网络，单跳的上限是 60 秒（`run_http_with_timeout`
/// 给的就是 60），每跳之前都敲一次（见 [`FileLock::touch`]），所以最长
/// 空档是 60 秒出头 —— 留三倍余量。
const LOCK_STALE_SECS: u64 = 180;

impl FileLock {
    /// 抢占 `target` 对应的锁，最多等 [`LOCK_WAIT_MS`]。
    pub fn acquire(target: &Path) -> Result<FileLock, String> {
        FileLock::acquire_for(target, std::time::Duration::from_millis(LOCK_WAIT_MS))
    }

    /// 同 [`FileLock::acquire`]，但可以指定等多久。
    pub fn acquire_for(target: &Path, wait: std::time::Duration) -> Result<FileLock, String> {
        let path = target.with_extension("lock");
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("创建目录 {} 失败：{}", parent.display(), e))?;
        }

        let token = new_token();
        let deadline = std::time::Instant::now() + wait;
        loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(mut file) => {
                    write_lock(&mut file, &token);
                    return Ok(FileLock { path, token });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if lock_is_stale(&path) && reap(&path) {
                        // 遗物已经收掉，回头再抢一次（可能被别人抢先，那就正常排队）
                        continue;
                    }
                    if std::time::Instant::now() >= deadline {
                        return Err(format!(
                            "账号文件正被另一个启动器实例使用（{}），等待后仍未释放。",
                            path.display()
                        ));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(40));
                }
                Err(e) => return Err(format!("无法创建锁文件 {}：{}", path.display(), e)),
            }
        }
    }

    /// 敲一下锁文件，把「最后一次有人动过」推到现在。
    ///
    /// 续期要跨五跳网络，慢的时候一分钟往上，而 [`lock_is_stale`] 看的是
    /// 文件修改时间。不敲的话，另一个启动器会以为这把锁的主人早被强杀了，
    /// 删掉重抢 —— 然后两边各写一次账号文件，后写的赢。
    ///
    /// 用 `write(true)` 而不是 `create_new`：文件要是已经不在了，说明锁已经
    /// 被别人抢走，这时候**不能**再新建一个来冒充自己还持有。
    /// 有一处毫秒级的窗口：`is_mine()` 与 `open` 之间，这把锁可能刚好被判废、
    /// 被别的实例删掉重建。那一下写下去，标记就落到了别人的锁文件里。
    /// 不丢数据（账号文件有它自己的锁），只是让对方误以为自己还持着锁 ——
    /// 要堵死得把「查看 + 写」并成一次原子操作，在这里不值得，写句注释认下它。
    pub fn touch(&self) -> bool {
        if !self.is_mine() {
            return false;
        }
        let Ok(mut file) = std::fs::OpenOptions::new().write(true).open(&self.path) else {
            return false;
        };
        write_lock(&mut file, &self.token);
        true
    }

    /// 锁文件现在写的还是不是自己。
    fn is_mine(&self) -> bool {
        lock_token(&self.path).as_deref() == Some(self.token.as_str())
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        // **只删写着自己 token 的那一份。** 被抢走过的话，文件里已经是别人的
        // 名字了，这时候再删就是把活人的锁踹掉 —— 而对方还以为自己持有。
        if self.is_mine() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// 一把锁的身份证：8 字节随机数写成十六进制。
fn new_token() -> String {
    use std::fmt::Write as _;
    super::random_bytes(8)
        .iter()
        .fold(String::new(), |mut out, b| {
            let _ = write!(out, "{:02x}", b);
            out
        })
}

/// 锁文件的内容：`<pid> <unix秒> <token>`。
fn write_lock(file: &mut std::fs::File, token: &str) {
    use std::io::Write;
    let _ = file.set_len(0);
    let _ = writeln!(file, "{} {} {}", std::process::id(), now_unix(), token);
}

/// 锁文件里写的身份证；读不到（不在了、是空文件、正在写）就是 `None`。
fn lock_token(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    text.split_whitespace().nth(2).map(str::to_string)
}

/// 锁文件放太久没动静，多半是持有者被强杀了。
fn lock_is_stale(path: &Path) -> bool {
    older_than(path, LOCK_STALE_SECS)
}

/// 这个文件多久没动过了。读不到就当它不老 —— 宁可多等，也不要抢活人的锁。
fn older_than(path: &Path, secs: u64) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return false;
    };
    modified
        .elapsed()
        .map(|age| age.as_secs() > secs)
        .unwrap_or(false)
}

/// 收掉一把过期的锁。**同一时刻只让一个进程收。**
///
/// 两个等待者同时看到「过期了」，各自 `remove_file` 再 `create_new`，就会
/// 变成：A 删掉、A 建好、B 的删除落到 A 刚建的那把上 —— 最后谁都没锁。
/// 所以收尸前要先抢一张票（另一个 `create_new` 文件），拿到票的才动手。
///
/// 拿到票之后**再看一眼**是不是真过期：刚才那个持有者可能正好敲了一下心跳。
fn reap(path: &Path) -> bool {
    let ticket = path.with_extension("lock.reap");
    let Ok(mut file) = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&ticket)
    else {
        // 别人正在收。票要是也放了很久，说明收尸的人自己也没了，撕掉重来。
        if older_than(&ticket, REAP_TICKET_SECS) {
            let _ = std::fs::remove_file(&ticket);
        }
        return false;
    };
    {
        use std::io::Write;
        let _ = writeln!(file, "{}", std::process::id());
    }
    drop(file);

    let done = lock_is_stale(path) && std::fs::remove_file(path).is_ok();
    let _ = std::fs::remove_file(&ticket);
    done
}

/// 在文件锁里做一次「读→改→写」，返回改完的列表。
///
/// 所有「从磁盘读一份、改一处、再写回去」的地方都该走这里：锁一拿住，
/// 中间就不会有第二个进程插进来把改动吃掉。
pub fn update<F>(path: &Path, work: F) -> Result<AccountStore, String>
where
    F: FnOnce(&mut AccountStore) -> Result<(), String>,
{
    update_within(path, std::time::Duration::from_millis(LOCK_WAIT_MS), work)
}

/// 同 [`update`]，但等锁的时长由调用方定。
///
/// 界面线程要用短等的那一档：它可能正被另一个进程的续期抱着锁（最长
/// 60 秒），在界面线程上干等那么久，玩家看到的就是「点了没反应」。
/// 宁可这一下没改成、把话说给玩家听，让他再点一次。
pub fn update_within<F>(
    path: &Path,
    wait: std::time::Duration,
    work: F,
) -> Result<AccountStore, String>
where
    F: FnOnce(&mut AccountStore) -> Result<(), String>,
{
    let _lock = FileLock::acquire_for(path, wait)?;
    // 这里必须是严格读：读不开就停。用 `load_or_default` 的话，一次临时占用
    // （杀毒软件扫描、另一台机器正在同步）就会让这一趟在空列表上加东西再存回去，
    // 磁盘上那本账号直接没了。
    let mut store = AccountStore::load_strict(path)?;
    work(&mut store)?;
    store.save(path)?;
    Ok(store)
}
/// 解开账号文件：种子**只读**，钥匙挨个试。
///
/// 读的时候绝不能顺手生成种子 —— 那会把「种子丢了」伪装成「文件坏了」，
/// 还会用一把新钥匙把玩家挡在门外，而他手里其实什么都没有。
///
/// 一共有几把钥匙：机器指纹有历史写法（见 [`crate::seal::machine_hints`]），
/// 同一个种子配不同写法就成了不同的钥匙。写只用规范写法，读要全都试 ——
/// 否则早先按另一种写法封的文件会当场变成「不是这台电脑上的」。
fn unseal_any_key(text: &str, path: &Path) -> Result<String, String> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let seed = crate::seal::load_seed(dir)?;
    let mut last = String::new();
    for hint in crate::seal::machine_hints()? {
        let key = crate::seal::derive_key(&seed, hint);
        match crate::seal::unseal(text, &key) {
            Ok(plain) => return Ok(plain),
            Err(message) => last = message,
        }
    }
    // 候选里没一个对得上：报最后一个原因（都是「不是这台电脑上的」），
    // 万一哪次是别的错，那句更像样的说明也不会被吞掉。
    Err(last)
}

/// 写路径上的钥匙：种子没有就生成一份。
///
/// 第一次存账号时还没有种子，这是唯一该生成它的地方。
///
/// 种子跟着账号文件走（同一个数据目录），这样即使两台机器的指纹撞了，
/// 也不会因为共用同一个密钥而互相能解。换台电脑时种子可能跟着文件一起
/// 被拷过去，但机器指纹变了，算出来的钥匙就对不上。
fn key_for_write(path: &Path) -> Result<[u8; 32], String> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let seed = match crate::seal::load_or_create_seed(dir) {
        Ok(seed) => seed,
        Err(message) => {
            // 种子坏了、旁边又没有账号文件：这把钥匙其实什么也没锁着，
            // 换一把不会有任何损失，留着它只会让玩家永远存不进第一个账号。
            //
            // 有账号文件时绝不能换 —— 那等于换钥匙，那些文件就再也打不开了。
            // 存在性问不出来时（metadata 报错）也当作「可能有」，宁可停下。
            if exists_as_file(path).unwrap_or(true) {
                return Err(message);
            }
            crate::logging::warn(message);
            crate::seal::replace_broken_seed(dir)?
        }
    };
    let hint = crate::seal::machine_hint()?;
    Ok(crate::seal::derive_key(&seed, hint))
}

/// 文件存在、写进去过东西，但按当前钥匙读不开。
///
/// 只用来守「别拿空列表覆盖」这一道门：读得开的空文件（真的一本账号都没有）
/// 不算，读到就返回 false。
fn is_unreadable_nonempty(path: &Path) -> bool {
    let Ok(raw) = std::fs::read(path) else {
        return false;
    };
    if raw.is_empty() {
        return false;
    }
    AccountStore::load(path).is_err()
}

/// 文件在不在，只有「确实不存在」才算不在。
///
/// `Path::is_file()` 在 metadata 出错时也回 false —— 杀软占着文件、网络盘抖一下、
/// 权限不够，全都会被当成「还没有账号文件」，然后一次保存就用空列表把真文件抹掉。
/// 这里只认 `NotFound`，其余错误一律往上抛，让调用方当作「读不开」处理。
fn exists_as_file(path: &Path) -> Result<bool, String> {
    match std::fs::metadata(path) {
        Ok(meta) => Ok(meta.is_file()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("无法查看 {}：{}", path.display(), e)),
    }
}

/// 读不开的账号文件被怎么处置了：备份在哪儿、原件有没有被挪开。
#[derive(Debug)]
pub struct Quarantine {
    /// 备份文件的路径；备份都没成功时没有。
    pub backup: Option<PathBuf>,
    /// 原件是不是已经挪到 `backup` 那儿去了。
    pub moved: bool,
}

/// 备份读不开的账号文件，并且——只在「内容确实坏了」时——把原件挪走。
///
/// 挪走是为了让下一次保存能落盘：原件一直躺在原地的话，`save` 会被
/// [`is_unreadable_nonempty`] 顶回来，玩家删不掉也加不进，界面永远卡在
/// 「账号没能存下来」。
///
/// 反过来，读都读不出来的情况（被占用、权限不足）不动原件：那多半是暂时的，
/// 挪走一份好文件会让玩家下次打开发现账号全没了。
pub fn quarantine_unreadable(path: &Path, message: &str) -> Quarantine {
    let backup = backup_unreadable(path);
    let moved = match (&backup, is_unreadable_nonempty(path)) {
        (Some(saved), true) => match std::fs::rename(path, saved) {
            Ok(()) => true,
            Err(e) => {
                crate::logging::warn(format!("把读不开的账号文件挪开失败：{}", e));
                false
            }
        },
        _ => false,
    };
    crate::logging::warn(format!(
        "无法读取账号文件：{}。{}",
        message,
        match (&backup, moved) {
            (Some(saved), true) => format!(
                "原文件已移至 {}，之后将从空列表重新开始。如需找回账号，请将备份文件改回原名后重新打开。",
                saved.display()
            ),
            (Some(saved), false) => format!(
                "原文件已备份至 {}。若继续操作，下次保存将覆盖该文件。",
                saved.display()
            ),
            (None, _) => "备份亦未成功，请手动复制一份留存。".to_string(),
        }
    ));
    Quarantine { backup, moved }
}

/// 把读不开的账号文件另存一份，返回备份路径。
///
/// 名字带时间戳而不是覆盖同名备份：玩家连续遇到两次损坏时，第一份也别丢。
///
/// 但**内容一模一样的不再复制**：文件一直坏着的话（另一台电脑拷来的、手改坏
/// 的），每读一次就多一份副本，几天就在数据目录里堆成一串同样的东西。
pub fn backup_unreadable(path: &Path) -> Option<PathBuf> {
    if !exists_as_file(path).unwrap_or(false) {
        return None;
    }
    if let Some(same) = existing_backup(path) {
        return Some(same);
    }
    let backup = path.with_extension(format!("json.broken-{}", now_unix()));
    match std::fs::copy(path, &backup) {
        Ok(_) => Some(backup),
        Err(_) => None,
    }
}

/// 同目录里已经有一份内容相同的 `*.broken-*` 了吗？
fn existing_backup(path: &Path) -> Option<PathBuf> {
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

/// 默认存储位置：`<账号目录>/accounts.json`。
///
/// 账号目录是 `%APPDATA%\aicraft`（见 [`crate::settings::accounts_dir`]），
/// 不跟着 exe 走：把启动器挪个文件夹不该等于登出。
pub fn default_path() -> PathBuf {
    crate::settings::accounts_dir().join("accounts.json")
}

/// 取一个「多少秒之后」的字段（`expires_in` 之类）。
///
/// [`Json::as_i64`] 会把小数截断，负数原样留着 —— 直接 `as u64` 回绕成
/// 一百多亿秒，也就是「永不过期」。这里统一夹到 `[0, 十年]`。
pub(crate) fn seconds_field(value: Option<&Json>, fallback: u64) -> u64 {
    const MAX_SECS: u64 = 10 * 365 * 24 * 60 * 60;
    value
        .and_then(|v| v.as_f64())
        .map(|n| n.clamp(0.0, MAX_SECS as f64) as u64)
        .unwrap_or(fallback)
}

/// 读过期时间字段。
///
/// 这个字段是**绝对时间点**（unix 秒），不是「多少秒之后」，所以上限
/// 要给到公元 9999 年而不是「十年后」—— 拿十年的秒数当上限，任何一份
/// 真实账号文件都会被削成 1992 年。
///
/// 负数、0、缺失一律按「没有期限」处理（0）；大到荒唐的数截住 ——
/// 一个 20 位的数不仅没有意义，还能让后面所有算术打滑。
pub(crate) const MAX_EXPIRY_UNIX: u64 = 253_402_300_799; // 9999-12-31T23:59:59Z

fn expires_at_field(item: &Json) -> u64 {
    match item.get("expires_at").and_then(|v| v.as_f64()) {
        Some(n) if n.is_finite() && n >= 1.0 => (n as u64).min(MAX_EXPIRY_UNIX),
        _ => 0,
    }
}

fn str_field(item: &Json, name: &str) -> Result<String, String> {
    item.get(name)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| format!("账号记录缺少字段 {}", name))
}

/// 当前 unix 时间戳（秒）。
pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 把文件的时间戳拨到某个时刻。测试「锁活太久算遗物」要用。
    fn set_modified(path: &std::path::Path, when: std::time::SystemTime) {
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(when))
            .unwrap();
    }

    fn sample() -> StoredAccount {
        StoredAccount {
            uuid: "uuid-1".to_string(),
            name: "Steve".to_string(),
            access_token: "mc-token".to_string(),
            refresh_token: Some("rt".to_string()),
            expires_at: 1_700_000_000,
            api_root: None,
            client_token: None,
            offline: false,
        }
    }

    #[test]
    fn third_party_accounts_survive_a_roundtrip() {
        let mut store = AccountStore::default();
        store.upsert(StoredAccount {
            uuid: "4f1e".to_string(),
            name: "皮肤站玩家".to_string(),
            access_token: "ys-token".to_string(),
            refresh_token: None,
            expires_at: 0,
            api_root: Some("https://littleskin.cn/api/yggdrasil".to_string()),
            client_token: Some("cli-1".to_string()),
            offline: false,
        });
        let back = AccountStore::from_json(&store.to_json()).unwrap();
        let account = &back.accounts[0];
        assert!(account.is_third_party());
        assert_eq!(account.client_token.as_deref(), Some("cli-1"));
        assert_eq!(
            account.api_root.as_deref(),
            Some("https://littleskin.cn/api/yggdrasil")
        );
        // user_type 必须是 mojang：authlib-injector 靠它接管认证
        assert_eq!(account.to_account().user_type, "mojang");
        // 没有过期时间的账号不算过期
        assert!(!account.is_expired(u64::MAX / 2));
        // 第三方账号即使没有 refresh_token 也能续期（走皮肤站自己的接口）
        assert!(account.can_refresh());
    }

    #[test]
    fn saved_files_are_sealed_not_plain() {
        let dir = crate::testutil::fresh_dir("store-seal");
        let path = dir.join("accounts.json");
        let mut store = AccountStore::default();
        store.upsert(StoredAccount::offline("星星"));
        store.save(&path).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        // 明文里能看到名字；封包里看不到
        assert!(!text.contains("星星"));
        assert!(text.contains(crate::seal::SEAL_MARKER));

        let back = AccountStore::load(&path).unwrap();
        assert_eq!(back.accounts.len(), 1);
        assert_eq!(back.accounts[0].name, "星星");
        // 种子跟着账号文件落在同一个目录里
        assert!(dir.join(crate::seal::SEED_FILE).is_file());
    }

    #[test]
    fn a_file_from_another_machine_is_refused() {
        let dir = crate::testutil::fresh_dir("store-other");
        let path = dir.join("accounts.json");
        // 用「另一台机器」的指纹封一份，再按当前机器读
        let seed = [3u8; 32];
        std::fs::write(dir.join(crate::seal::SEED_FILE), "03".repeat(32)).unwrap();
        let other = crate::seal::derive_key(&seed, "another-computer|XYZ|other-profile");
        let mut store = AccountStore::default();
        store.upsert(StoredAccount::offline("星星"));
        std::fs::write(&path, crate::seal::seal(&store.to_json(), &other)).unwrap();

        let err = AccountStore::load(&path).unwrap_err();
        assert!(err.contains("不是这台电脑"), "实际是：{}", err);
    }

    #[test]
    fn a_file_sealed_under_the_old_spelling_still_opens() {
        // 指纹现在的规范写法是全小写、去掉末尾反斜杠；早先按原样拼。
        // 已经存过账号的人手里是按旧写法封的文件 —— 读的时候要挨个候选试，
        // 不然升级一版启动器就等于「不是这台电脑」了。
        let hints = crate::seal::machine_hints().unwrap();
        let dir = crate::testutil::fresh_dir("store-old-spelling");
        let path = dir.join("accounts.json");
        let seed = [9u8; 32];
        std::fs::write(dir.join(crate::seal::SEED_FILE), "09".repeat(32)).unwrap();
        let mut store = AccountStore::default();
        store.upsert(StoredAccount::offline("星星"));
        std::fs::write(
            &path,
            crate::seal::seal(
                &store.to_json(),
                &crate::seal::derive_key(&seed, &hints[hints.len() - 1]),
            ),
        )
        .unwrap();

        let back = AccountStore::load(&path).expect("旧写法封的文件也该读得开");
        assert_eq!(back.accounts[0].name, "星星");
    }

    #[test]
    fn an_offline_name_derives_the_same_uuid_every_time() {
        let a = StoredAccount::offline("星星");
        let b = StoredAccount::offline("星星");
        assert_eq!(a.uuid, b.uuid);
        assert!(a.offline);
        assert!(!a.can_refresh());
        // 转成启动账户后就是纯离线：legacy + 占位令牌
        let account = a.to_account();
        assert_eq!(account.user_type, "legacy");
        assert_eq!(account.access_token, "0".repeat(32));
        // 去掉首尾空格，名字不该带空白
        assert_eq!(StoredAccount::offline("  星星  ").name, "星星");
    }

    #[test]
    fn the_last_used_account_is_remembered_across_a_roundtrip() {
        let mut store = AccountStore::default();
        store.upsert(StoredAccount::offline("甲"));
        store.upsert(StoredAccount::offline("乙"));
        // upsert 记下「最近用的是谁」，但不动位置
        assert_eq!(store.current().map(|a| a.name.as_str()), Some("乙"));

        let back = AccountStore::from_json(&store.to_json()).unwrap();
        assert_eq!(back.last_uuid, store.last_uuid);
        assert_eq!(back.current().map(|a| a.name.as_str()), Some("乙"));
        // 离线标记也要存活
        assert!(back.accounts[0].offline);
    }

    #[test]
    fn selecting_an_account_leaves_the_list_where_it_was() {
        let mut store = AccountStore::default();
        store.upsert(StoredAccount::offline("甲"));
        let target = store.accounts[0].uuid.clone();
        store.upsert(StoredAccount::offline("乙"));
        let before: Vec<String> = store.accounts.iter().map(|a| a.name.clone()).collect();

        assert!(store.select(&target));
        assert_eq!(store.current().map(|a| a.name.as_str()), Some("甲"));
        // 顺序原样：换个账号不该让整张列表洗一遍
        let after: Vec<String> = store.accounts.iter().map(|a| a.name.clone()).collect();
        assert_eq!(before, after);
        // 不认识的 UUID 不改变现状
        assert!(!store.select("nope"));
        assert_eq!(store.current().map(|a| a.name.as_str()), Some("甲"));
    }

    #[test]
    fn the_list_is_grouped_by_account_kind() {
        let mut store = AccountStore::default();
        // 故意倒着加：离线先进，正版最后进
        store.upsert(StoredAccount::offline("离线甲"));
        store.upsert(StoredAccount {
            api_root: Some("https://example.invalid".to_string()),
            offline: false,
            ..StoredAccount::offline("第三方甲")
        });
        store.upsert(sample());
        store.upsert(StoredAccount::offline("离线乙"));

        let ranks: Vec<u8> = store.accounts.iter().map(|a| a.rank()).collect();
        assert_eq!(ranks, vec![0, 1, 2, 2], "正版 → 第三方 → 离线");
        // 组内保持加入顺序，不是按名字也不是按最近使用
        let names: Vec<&str> = store.accounts.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, vec!["Steve", "第三方甲", "离线甲", "离线乙"]);
    }

    #[test]
    fn an_old_file_is_regrouped_when_it_is_read() {
        // 老版本按「最近使用」存，正版可能被挤到离线后面。
        let text = r#"{"version":1,"last_uuid":"off","accounts":[
            {"uuid":"off","name":"离线","access_token":"0000","offline":true},
            {"uuid":"ms","name":"正版","access_token":"tok"}
        ]}"#;
        let store = AccountStore::from_json(text).unwrap();
        let names: Vec<&str> = store.accounts.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, vec!["正版", "离线"]);
        // 当前账号还是老文件里记的那个，不因为归位而改变
        assert_eq!(store.current().map(|a| a.name.as_str()), Some("离线"));
    }

    #[test]
    fn removing_the_current_account_falls_back_to_another() {
        let mut store = AccountStore::default();
        store.upsert(StoredAccount::offline("甲"));
        let first = store.accounts[0].uuid.clone();
        store.upsert(StoredAccount::offline("乙"));
        assert_eq!(store.current().map(|a| a.name.as_str()), Some("乙"));

        assert!(store.remove(&store.last_uuid.clone()));
        assert!(store.last_uuid.is_empty());
        assert_eq!(store.current().map(|a| a.name.as_str()), Some("甲"));
        assert_eq!(
            store.current().map(|a| a.uuid.as_str()),
            Some(first.as_str())
        );

        // 删光之后没有当前账号，但也不该 panic
        assert!(store.remove(&first));
        assert!(store.current().is_none());
    }

    #[test]
    fn microsoft_accounts_stay_msa() {
        let mut store = AccountStore::default();
        store.upsert(sample());
        let back = AccountStore::from_json(&store.to_json()).unwrap();
        let account = &back.accounts[0];
        assert!(!account.is_third_party());
        assert_eq!(account.to_account().user_type, "msa");
        assert!(account.is_expired(1_700_000_000));
        assert!(account.can_refresh());
    }

    fn temp_path(name: &str) -> PathBuf {
        // 用测试辅助而不是裸 %TEMP%：本机对临时目录的固定路径有写入限制，
        // 直接 create_dir_all 会拿到 PermissionDenied（见 src/testutil.rs）。
        crate::testutil::fresh_dir(&format!("store-{}", name)).join("accounts.json")
    }

    #[test]
    fn roundtrip_preserves_fields() {
        let mut store = AccountStore::default();
        store.upsert(sample());

        let text = store.to_json();
        let back = AccountStore::from_json(&text).unwrap();
        assert_eq!(back, store);
        assert_eq!(back.accounts[0].refresh_token.as_deref(), Some("rt"));
        assert_eq!(back.accounts[0].expires_at, 1_700_000_000);
    }

    #[test]
    fn missing_refresh_token_is_optional() {
        let account = StoredAccount {
            refresh_token: None,
            ..sample()
        };
        let mut store = AccountStore::default();
        store.upsert(account);
        let back = AccountStore::from_json(&store.to_json()).unwrap();
        assert!(back.accounts[0].refresh_token.is_none());
    }

    #[test]
    fn upsert_replaces_the_same_uuid_in_place() {
        let mut store = AccountStore::default();
        store.upsert(StoredAccount {
            name: "Old".to_string(),
            ..sample()
        });
        store.upsert(StoredAccount {
            uuid: "uuid-2".to_string(),
            name: "Alex".to_string(),
            ..sample()
        });
        store.upsert(StoredAccount {
            name: "New".to_string(),
            ..sample()
        });

        assert_eq!(store.accounts.len(), 2);
        // 同 UUID 原地更新，不搬家：续期换了 token 也不该让卡片跳位置
        assert_eq!(store.accounts[0].name, "New");
        assert_eq!(store.accounts[1].uuid, "uuid-2");
        // 最近用的是谁，仍然记得
        assert_eq!(store.last_uuid, store.accounts[0].uuid);
    }

    #[test]
    fn save_and_load_on_disk() {
        let path = temp_path("disk");
        let mut store = AccountStore::default();
        store.upsert(sample());

        store.save(&path).unwrap();
        let loaded = AccountStore::load(&path).unwrap();
        assert_eq!(loaded, store);

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn missing_file_is_empty_store() {
        let store = AccountStore::load_or_default(&temp_path("missing"));
        assert!(store.accounts.is_empty());
    }

    #[test]
    fn an_unreadable_file_is_backed_up_before_being_written_over() {
        let dir = crate::testutil::fresh_dir("store-broken-backup");
        let path = dir.join("accounts.json");
        // 别台电脑封的（或手改坏的）：load 会失败
        std::fs::write(&path, "这不是账号文件").unwrap();

        let store = AccountStore::load_or_default(&path);
        assert!(store.accounts.is_empty(), "读不开就当作空列表");

        // 关键：原件被留了一份，之后 save 覆盖掉也不至于无迹可寻
        let backups: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.contains("broken"))
            .collect();
        assert_eq!(backups.len(), 1, "应当留下正好一份备份：{:?}", backups);
        let saved = std::fs::read_to_string(dir.join(&backups[0])).unwrap();
        assert_eq!(saved, "这不是账号文件", "备份必须是原样的字节");
        assert!(
            !path.exists(),
            "内容确实坏掉的原件要挪开，不然之后每次保存都会被守卫顶回来"
        );
    }
    #[test]
    fn printing_the_store_does_not_print_the_tokens() {
        let mut store = AccountStore::default();
        store.upsert(StoredAccount {
            access_token: "mc-secret-token".to_string(),
            refresh_token: Some("msa-refresh-secret".to_string()),
            client_token: Some("client-secret".to_string()),
            ..sample()
        });

        // 最省事的泄露方式就是这个：调试时顺手 `{:?}` 一下
        let text = format!("{:?}", store);
        for secret in ["mc-secret-token", "msa-refresh-secret", "client-secret"] {
            assert!(!text.contains(secret), "{} 漏出来了：{}", secret, text);
        }
        // 名字、UUID 这些排查时要看的照旧留着
        assert!(text.contains(&store.accounts[0].name));
    }

    #[test]
    fn an_empty_store_refuses_to_overwrite_an_unreadable_file() {
        let dir = crate::testutil::fresh_dir("store-guard-overwrite");
        let path = dir.join("accounts.json");
        std::fs::write(&path, "这不是账号文件").unwrap();

        // 直接对着坏文件存空列表：没经过 load_or_default，守卫就得拦住
        let store = AccountStore::default();
        let err = store.save(&path).unwrap_err();
        assert!(err.contains("没有写入"), "实际是：{}", err);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "这不是账号文件",
            "被保护的原件不该被动过"
        );
    }

    /// 读不开的坏文件挪开之后，新的账号真能存进去 —— 不然玩家会卡在死胡同里。
    #[test]
    fn a_quarantined_file_no_longer_blocks_saving() {
        let dir = crate::testutil::fresh_dir("store-quarantine-save");
        let path = dir.join("accounts.json");
        std::fs::write(&path, "这不是账号文件").unwrap();

        let empty = AccountStore::load_or_default(&path);
        assert!(empty.accounts.is_empty());

        let mut fresh = AccountStore::default();
        fresh.upsert(StoredAccount::offline("新来的"));
        fresh.save(&path).expect("原件挪开之后就该能写了");
        let back = AccountStore::load(&path).unwrap();
        assert_eq!(back.accounts.len(), 1);
        assert_eq!(back.accounts[0].name, "新来的");
    }

    /// 文件的「存在性」问不出来的时候，不能当成不存在。
    #[test]
    fn an_unanswerable_metadata_question_is_not_an_absent_file() {
        // 只认 NotFound：别的错误都得往上抛，否则一次保存就把真文件抹了
        let missing = crate::testutil::fresh_dir("store-exists-missing").join("nope.json");
        assert!(!exists_as_file(&missing).unwrap());

        let dir = crate::testutil::fresh_dir("store-exists-dir");
        assert!(!exists_as_file(&dir).unwrap(), "同名目录不算账号文件");
        let path = dir.join("accounts.json");
        std::fs::write(&path, "{}").unwrap();
        assert!(exists_as_file(&path).unwrap());
    }

    /// 两个线程同时续期：第二个拿到锁之后先复查，不该再跑一趟网络。
    #[test]
    fn a_second_renewal_after_the_lock_finds_nothing_to_do() {
        let dir = crate::testutil::fresh_dir("store-renew-once");
        let path = dir.join("accounts.json");
        let mut store = AccountStore::default();
        store.upsert(StoredAccount {
            // 远未到期：needs_renewal 为假，模拟「第一位刚续完」
            expires_at: now_unix() + 86_400,
            ..sample()
        });
        store.save(&path).unwrap();

        // 空队列：真发出去一个请求，mock 就会报「没有更多响应」
        let http = MockHttp::new(Vec::new());
        let first = renew_in_place(&path, "uuid-1", &http, "client-1", false, |_| {}).unwrap();
        assert!(http.log.borrow().is_empty(), "没到期就不该联网");
        assert_eq!(first.uuid, "uuid-1");

        // 再续一次也一样：锁里复查发现不用续，直接返回，一步网络都不跑
        let again = renew_in_place(&path, "uuid-1", &http, "client-1", false, |_| {}).unwrap();
        assert!(http.log.borrow().is_empty());
        assert_eq!(again.uuid, "uuid-1");
    }

    #[test]
    fn an_empty_store_still_saves_over_a_readable_file() {
        // 玩家把账号全删光了：这是一次合法的「空」，不该被上面那道门挡下
        let dir = crate::testutil::fresh_dir("store-empty-ok");
        let path = dir.join("accounts.json");
        let mut store = AccountStore::default();
        store.upsert(StoredAccount::offline("星星"));
        store.save(&path).unwrap();

        let empty = AccountStore::default();
        empty.save(&path).unwrap();
        assert!(AccountStore::load(&path).unwrap().accounts.is_empty());
    }

    #[test]
    fn broken_json_is_an_error_not_a_panic() {
        assert!(AccountStore::from_json("{oops").is_err());
        assert!(AccountStore::from_json("{}").is_err());
        assert!(AccountStore::from_json(r#"{"accounts":[{"uuid":"u"}]}"#).is_err());
    }

    #[test]
    fn expiry_has_a_safety_margin() {
        let account = StoredAccount {
            expires_at: 10_000,
            ..sample()
        };
        // 余量之内还没到期，过了余量就按过期算
        assert!(!account.is_expired(10_000 - RENEW_MARGIN_SECS - 1));
        assert!(account.is_expired(10_000 - RENEW_MARGIN_SECS));
        assert!(account.is_expired(10_000));
        assert!(account.is_expired(10_001));
    }

    /// 正版账号没有过期时间，不能当成「永不过期」。
    ///
    /// 这个 0 只可能来自读文件时的缺字段或者老残值；正版令牌一定有期限。
    /// 从前这里直接放过，结果是一个早该换掉的令牌被一直用下去。
    #[test]
    fn a_genuine_account_without_an_expiry_is_treated_as_expired() {
        let account = StoredAccount {
            expires_at: 0,
            ..sample()
        };
        assert!(account.is_expired(1_700_000_000));
        assert!(account.needs_renewal(1_700_000_000));
    }

    /// 第三方和离线账号的 0 是「本来就不按时间判失效」，别乱续。
    #[test]
    fn third_party_and_offline_accounts_are_not_expired_by_the_zero() {
        let third_party = StoredAccount {
            expires_at: 0,
            api_root: Some("https://skin.example.com/api/yggdrasil".to_string()),
            ..sample()
        };
        assert!(!third_party.is_expired(u64::MAX / 2));
        // 皮肤站能自动续期，但没有期限就没有「提前续」这回事
        assert!(!third_party.needs_renewal(u64::MAX / 2));

        let offline = StoredAccount::offline("星星");
        assert!(!offline.is_expired(u64::MAX / 2));
        assert!(!offline.needs_renewal(u64::MAX / 2));
    }

    /// 负的过期时间不能被 `as u64` 回绕成一百多亿秒（= 永不过期）。
    #[test]
    fn a_negative_expiry_does_not_wrap_around() {
        let text = r#"{"accounts":[{"uuid":"u","name":"n","access_token":"t","expires_at":-1}]}"#;
        let store = AccountStore::from_json(text).unwrap();
        assert_eq!(store.accounts[0].expires_at, 0);
        // 读成 0 之后按「正版缺期限」判，也就是该续
        assert!(store.accounts[0].is_expired(1_700_000_000));

        // 大到荒唐的正数同样截住，别让后面的算术打滑
        let text = r#"{"accounts":[{"uuid":"u","name":"n","access_token":"t","expires_at":1e30}]}"#;
        let store = AccountStore::from_json(text).unwrap();
        assert_eq!(store.accounts[0].expires_at, MAX_EXPIRY_UNIX);
    }

    /// 快到期时提前续，别等彻底过期（安装可能十几分钟）。
    #[test]
    fn a_token_about_to_expire_is_renewed_ahead_of_time() {
        let account = StoredAccount {
            expires_at: 10_000,
            ..sample()
        };
        assert!(!account.needs_renewal(10_000 - RENEW_LEAD_SECS - 1));
        assert!(account.needs_renewal(10_000 - RENEW_LEAD_SECS));
        assert!(account.needs_renewal(10_000));
        // 离得还远就不动它
        assert!(!account.needs_renewal(0));
    }

    #[test]
    fn remove_deletes_only_that_account() {
        let mut store = AccountStore::default();
        store.upsert(sample());
        store.upsert(StoredAccount {
            uuid: "uuid-2".to_string(),
            ..sample()
        });
        assert!(store.remove("uuid-1"));
        assert!(!store.remove("uuid-1"));
        assert_eq!(store.accounts.len(), 1);
        assert_eq!(store.accounts[0].uuid, "uuid-2");
    }

    use crate::auth::testutil::MockHttp;
    use crate::transport::HttpResponse;

    fn ok(body: &str) -> HttpResponse {
        HttpResponse {
            status: 200,
            body: body.to_string(),
        }
    }

    /// 续期要走的五跳响应：微软令牌 → XBL → XSTS → Minecraft → 档案。
    fn refresh_responses(token_body: &str, mc_body: &str) -> MockHttp {
        MockHttp::new(vec![
            ok(token_body),
            ok(r#"{"Token":"xbl","DisplayClaims":{"xui":[{"uhs":"uhs-1"}]}}"#),
            ok(r#"{"Token":"xsts","DisplayClaims":{"xui":[{"uhs":"uhs-1"}]}}"#),
            ok(mc_body),
            ok(r#"{"id":"uuid-1","name":"Steve"}"#),
        ])
    }

    #[test]
    fn refresh_renews_tokens_and_rotates_refresh_token() {
        let mock = refresh_responses(
            r#"{"access_token":"msa-2","refresh_token":"rt-2","expires_in":3600}"#,
            r#"{"access_token":"mc-2","expires_in":86400}"#,
        );

        let mut account = StoredAccount {
            expires_at: 1,
            ..sample()
        };
        let renewed = account.refresh(&mock, "client-1").unwrap();

        assert_eq!(renewed.username, "Steve");
        assert_eq!(renewed.access_token, "mc-2");
        assert_eq!(account.access_token, "mc-2");
        assert_eq!(account.refresh_token.as_deref(), Some("rt-2"));
        assert!(account.expires_at > 1_700_000_000);
        assert_eq!(
            mock.log.borrow()[0].1,
            "https://login.microsoftonline.com/consumers/oauth2/v2.0/token"
        );
    }

    #[test]
    fn refresh_keeps_old_refresh_token_when_not_rotated() {
        let mock = refresh_responses(
            r#"{"access_token":"msa-2","expires_in":3600}"#,
            r#"{"access_token":"mc-2"}"#,
        );

        let mut account = sample();
        account.refresh(&mock, "client-1").unwrap();
        assert_eq!(account.refresh_token.as_deref(), Some("rt"));
    }

    #[test]
    fn refresh_without_refresh_token_is_invalid_grant() {
        let mock = MockHttp::new(Vec::new());
        let mut account = StoredAccount {
            refresh_token: None,
            ..sample()
        };
        let error = account.refresh(&mock, "client-1").unwrap_err();
        assert_eq!(error.kind, AuthErrorKind::InvalidGrant);
    }

    /// 第三方账号走皮肤站那条续期，别去碰微软。
    #[test]
    fn refresh_any_sends_third_party_accounts_to_their_own_server() {
        let mock = MockHttp::new(vec![HttpResponse {
            status: 200,
            body: r#"{"accessToken":"new-token","clientToken":"new-client","selectedProfile":{"id":"4f1e","name":"改了名"}}"#
                .to_string(),
        }]);
        let mut account = StoredAccount {
            api_root: Some("https://skin.example.com/api/yggdrasil".to_string()),
            client_token: Some("old-client".to_string()),
            ..sample()
        };

        account.refresh_any(&mock, "client-1").unwrap();

        assert_eq!(account.access_token, "new-token");
        assert_eq!(account.client_token.as_deref(), Some("new-client"));
        assert_eq!(account.name, "改了名");
        // Yggdrasil 不给过期时间，0 表示不按时间判失效
        assert_eq!(account.expires_at, 0);
        let url = mock.log.borrow()[0].1.clone();
        assert_eq!(
            url,
            "https://skin.example.com/api/yggdrasil/authserver/refresh"
        );
    }

    /// 正版账号仍然走原来那条微软五跳。
    #[test]
    fn refresh_any_leaves_microsoft_accounts_on_the_msa_route() {
        let mock = refresh_responses(
            r#"{"access_token":"msa-2","refresh_token":"rt-2","expires_in":3600}"#,
            r#"{"access_token":"mc-2","expires_in":86400}"#,
        );
        let mut account = StoredAccount {
            expires_at: 1,
            ..sample()
        };

        account.refresh_any(&mock, "client-1").unwrap();

        assert_eq!(account.access_token, "mc-2");
        assert!(account.expires_at > 1_700_000_000);
    }

    /// 微软换了令牌、后面几跳却断开：新令牌必须已经落盘。
    ///
    /// refresh token 是一次性的，微软在换令牌那一跳就把旧的作废了。
    /// 要是等 Xbox 四跳也跑完才一起写，中间一断网，玩家手里就只剩下
    /// 一个已经失效的旧令牌 —— 下次打开只能重新登录。
    #[test]
    fn a_rotated_refresh_token_is_saved_before_the_rest_of_the_renewal() {
        let dir = crate::testutil::fresh_dir("store-renew-half");
        let path = dir.join("accounts.json");
        let mut store = AccountStore::default();
        store.upsert(sample());
        store.save(&path).unwrap();

        // 第一跳给新令牌，第二跳就断了
        let mock = MockHttp::new(vec![
            ok(r#"{"access_token":"msa-2","refresh_token":"rt-2","expires_in":3600}"#),
            HttpResponse {
                status: 500,
                body: String::new(),
            },
        ]);
        let err = renew_in_place(&path, "uuid-1", &mock, "client-1", true, |_| {}).unwrap_err();
        assert!(matches!(err, RenewError::Auth(_)), "实际是：{:?}", err);

        let back = AccountStore::load(&path).unwrap();
        assert_eq!(
            back.accounts[0].refresh_token.as_deref(),
            Some("rt-2"),
            "换到的新令牌必须当场存下来"
        );
        // 但进游戏用的那个令牌不能跟着变：这一段拿回来的是**微软**令牌，
        // 写进 access_token 就是拿一把开不了门的钥匙配旧的过期时间，
        // 之后 is_expired / needs_renewal 都会说「还能用」。
        assert_eq!(
            back.accounts[0].access_token, "mc-token",
            "微软令牌不该写进 access_token"
        );
        assert_eq!(
            back.accounts[0].expires_at, 1_700_000_000,
            "过期时间也不该跟着这一段动"
        );
    }

    /// 续期回来的是另一个账号：不许把 A 的令牌写进 B 的条目。
    #[test]
    fn a_renewal_for_another_uuid_is_refused() {
        let dir = crate::testutil::fresh_dir("store-renew-uuid");
        let path = dir.join("accounts.json");
        let mut store = AccountStore::default();
        store.upsert(StoredAccount {
            uuid: "uuid-9".to_string(),
            ..sample()
        });
        store.save(&path).unwrap();

        // 五跳都通，但档案回来的是 uuid-1（不是这条记录的 uuid-9）
        let mock = refresh_responses(
            r#"{"access_token":"msa-2","refresh_token":"rt-2","expires_in":3600}"#,
            r#"{"access_token":"mc-2","expires_in":86400}"#,
        );
        let err = renew_in_place(&path, "uuid-9", &mock, "client-1", true, |_| {}).unwrap_err();
        match &err {
            RenewError::Auth(e) => {
                assert!(
                    e.detail.contains("不是这条记录原来的"),
                    "实际是：{}",
                    e.detail
                );
            }
            other => panic!("该是 Auth，实际是：{:?}", other),
        }

        let back = AccountStore::load(&path).unwrap();
        assert_eq!(back.accounts[0].name, "Steve");
        assert_eq!(back.accounts[0].uuid, "uuid-9", "记录归属不该被改掉");
        // 核对发生在落盘之后：新 refresh token 已经进去了（那是这条记录
        // 自己的东西，下次续期要靠它），但别人的 Minecraft 令牌不许混进来。
        assert_eq!(back.accounts[0].access_token, "mc-token");
    }

    /// 续期期间要一直敲锁，否则活人手里的锁会被当成遗物抢走。
    ///
    /// 续期跨五跳网络，单跳上限 60 秒。判废线是 180 秒，所以只要每跳敲一下，
    /// 就不会有第二个启动器闯进来各写一次。
    #[test]
    fn a_lock_that_is_still_being_worked_on_is_not_stale() {
        let dir = crate::testutil::fresh_dir("store-lock-beat");
        let path = dir.join("accounts.json");
        let lock = FileLock::acquire(&path).unwrap();
        let lock_file = path.with_extension("lock");

        // 把锁文件的时间戳往前拨到「快判废」的位置
        let old =
            std::time::SystemTime::now() - std::time::Duration::from_secs(LOCK_STALE_SECS - 5);
        set_modified(&lock_file, old);
        assert!(!lock_is_stale(&lock_file), "还没到判废线");

        // 敲一下，时间推回现在
        assert!(lock.touch(), "锁还在自己手上，敲得响");
        let age = std::fs::metadata(&lock_file)
            .unwrap()
            .modified()
            .unwrap()
            .elapsed()
            .unwrap();
        assert!(age.as_secs() < 5, "敲完应该几乎是现在，实际 {:?}", age);
        assert!(!lock_is_stale(&lock_file));

        // 越过判废线就该被判成遗物 —— 这是另一头，别把线也一起改没了
        set_modified(
            &lock_file,
            std::time::SystemTime::now() - std::time::Duration::from_secs(LOCK_STALE_SECS + 5),
        );
        assert!(lock_is_stale(&lock_file), "过了线就该能抢");
    }

    /// 锁已经被别人抢走时，`touch` 不许自己造一个新的出来。
    #[test]
    fn touching_a_lock_someone_else_took_does_not_recreate_it() {
        let dir = crate::testutil::fresh_dir("store-lock-gone");
        let path = dir.join("accounts.json");
        let lock = FileLock::acquire(&path).unwrap();
        let lock_file = path.with_extension("lock");

        std::fs::remove_file(&lock_file).unwrap();
        assert!(!lock.touch(), "文件都不在了，敲不响");
        assert!(!lock_file.exists(), "更不该凭空造一个出来");
    }

    /// 锁被抢走之后，原来的持有者 `Drop` 时不许把别人的锁删掉。
    ///
    /// 收尸的人只删了文件、还没建好新锁的那一瞬间，老持有者正好结束 ——
    /// 无条件 `remove_file` 的话，删的是收尸的人马上要写进去的那把。
    #[test]
    fn a_lock_that_was_taken_away_is_not_deleted_by_its_old_owner() {
        let dir = crate::testutil::fresh_dir("store-lock-stolen");
        let path = dir.join("accounts.json");
        let old = FileLock::acquire(&path).unwrap();
        let lock_file = path.with_extension("lock");

        // 模拟「被收尸、被别人重新抢到」：锁文件换成另一个 token
        std::fs::remove_file(&lock_file).unwrap();
        let new = FileLock::acquire(&path).unwrap();
        assert_ne!(old.token, new.token, "两次抢到的锁不该是同一个身份证");

        drop(old);
        assert!(lock_file.exists(), "别人的锁被前一个持有者删掉了");
        assert_eq!(lock_token(&lock_file).as_deref(), Some(new.token.as_str()));
        assert!(new.touch(), "新持有者还能正常敲锁");
    }

    /// 等锁没等到，但对方已经把同一个账号续好了：直接用，别报错。
    ///
    /// 续期要跨五跳网络，两个人同时点刷新的话，后一位本来就该等；等到了
    /// 还报「正被另一个启动器使用」，玩家只会以为坏了。
    #[test]
    fn a_renewal_that_someone_else_finished_is_reused_instead_of_retried() {
        let dir = crate::testutil::fresh_dir("store-renew-already");
        let path = dir.join("accounts.json");
        let mut store = AccountStore::default();
        // 刚续好：一天有效期，离该续还早（`sample()` 自带的时间戳是过去）
        store.upsert(StoredAccount {
            expires_at: now_unix() + 86_400,
            ..sample()
        });
        store.save(&path).unwrap();

        assert!(renewed_by_someone_else(&path, "uuid-1").is_some());

        // 该续了（令牌快过期）就不算数，得自己再来一趟
        store.accounts[0].expires_at = now_unix() + 10;
        store.save(&path).unwrap();
        assert!(renewed_by_someone_else(&path, "uuid-1").is_none());

        // 别的账号、或者这条已经不在了，都不算
        store.accounts[0].expires_at = 1_700_000_000;
        store.save(&path).unwrap();
        assert!(renewed_by_someone_else(&path, "uuid-2").is_none());
    }

    /// 两个人同时抢一把过期锁：只有一个能把它收掉。
    ///
    /// 都 `remove_file` 再 `create_new` 的话，A 建好的那把会被 B 的删除
    /// 顺手带走 —— 最后谁都没锁。收尸票保证只有一个人动手。
    #[test]
    fn only_one_waiter_may_reap_a_stale_lock() {
        let dir = crate::testutil::fresh_dir("store-lock-reap");
        let path = dir.join("accounts.json");
        let lock_file = path.with_extension("lock");
        std::fs::write(&lock_file, "1 2 遗物").unwrap();
        set_modified(
            &lock_file,
            std::time::SystemTime::now() - std::time::Duration::from_secs(LOCK_STALE_SECS + 5),
        );

        // 收尸票已经被别人拿着：这一位必须放手
        let ticket = lock_file.with_extension("lock.reap");
        std::fs::write(&ticket, "999").unwrap();
        assert!(!reap(&lock_file), "票不在自己手上，不该动手");
        assert!(lock_file.exists(), "更不该把别人的锁删了");

        // 票被撕掉之后才轮到自己
        std::fs::remove_file(&ticket).unwrap();
        assert!(reap(&lock_file), "票到手了，遗物该收");
        assert!(!lock_file.exists());
        assert!(!ticket.exists(), "收完要把票还回去");
    }

    /// `update` 把改动写进去，并且用完就把锁撤掉。
    #[test]
    fn updating_under_the_lock_writes_and_releases() {
        let dir = crate::testutil::fresh_dir("store-lock-ok");
        let path = dir.join("accounts.json");

        let store = update(&path, |saved| {
            saved.upsert(StoredAccount::offline("星星"));
            Ok(())
        })
        .unwrap();
        assert_eq!(store.accounts.len(), 1);
        assert_eq!(AccountStore::load(&path).unwrap().accounts.len(), 1);
        assert!(
            !path.with_extension("lock").exists(),
            "锁文件用完就该撤掉，不然下次会当成没放开"
        );
    }

    /// 闭包半路报错：文件不动，锁照撤。
    #[test]
    fn a_failed_update_leaves_the_file_alone() {
        let dir = crate::testutil::fresh_dir("store-lock-fail");
        let path = dir.join("accounts.json");
        let mut store = AccountStore::default();
        store.upsert(StoredAccount::offline("原来的"));
        store.save(&path).unwrap();

        let err = update(&path, |saved| {
            saved.upsert(StoredAccount::offline("新来的"));
            Err("算到一半发现不对".to_string())
        })
        .unwrap_err();
        assert!(err.contains("算到一半"), "实际是：{}", err);

        let back = AccountStore::load(&path).unwrap();
        assert_eq!(back.accounts.len(), 1);
        assert_eq!(back.accounts[0].name, "原来的");
        assert!(!path.with_extension("lock").exists());
    }
    /// 严格读：文件在、读不开就报错，而不是悄悄当成空列表。
    #[test]
    fn a_strict_load_refuses_to_pretend_the_file_is_empty() {
        let dir = crate::testutil::fresh_dir("store-strict");
        let path = dir.join("accounts.json");
        std::fs::write(&path, "这不是账号文件").unwrap();

        assert!(AccountStore::load_strict(&path).is_err(), "读不开就该停");
        // 文件根本不在的时候不算错：那是第一次打开启动器
        let fresh = dir.join("nothing.json");
        assert!(
            AccountStore::load_strict(&fresh)
                .unwrap()
                .accounts
                .is_empty()
        );
    }

    /// 写路径读不开时，宁可报错也不能在空列表上加东西再存回去。
    #[test]
    fn an_update_over_an_unreadable_file_changes_nothing() {
        let dir = crate::testutil::fresh_dir("store-strict-update");
        let path = dir.join("accounts.json");
        std::fs::write(&path, "这不是账号文件").unwrap();

        let err = update(&path, |saved| {
            saved.upsert(StoredAccount::offline("新来的"));
            Ok(())
        })
        .unwrap_err();
        assert!(!err.is_empty());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "这不是账号文件",
            "原件一个字都不该动"
        );
    }

    /// 同一个坏文件读很多次，只留一份备份。
    #[test]
    fn the_same_broken_file_is_only_backed_up_once() {
        let dir = crate::testutil::fresh_dir("store-backup-once");
        let path = dir.join("accounts.json");
        std::fs::write(&path, "这不是账号文件").unwrap();

        let first = backup_unreadable(&path).unwrap();
        let second = backup_unreadable(&path).unwrap();
        assert_eq!(first, second, "内容一样就复用那一份");
        let count = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains("broken"))
            .count();
        assert_eq!(count, 1);
    }

    /// 版本号比这个版本新的文件，不能硬着头皮读。
    #[test]
    fn a_file_from_a_newer_launcher_is_refused() {
        let newer = format!(r#"{{"version":{},"accounts":[]}}"#, STORE_VERSION + 1);
        let err = AccountStore::from_json(&newer).unwrap_err();
        assert!(err.contains("更新版本"), "实际是：{}", err);
        // 没写版本号的老文件照旧能读
        assert!(AccountStore::from_json(r#"{"accounts":[]}"#).is_ok());
    }

    /// 空名字的离线账号会变成一片空白，给它一个能显示的默认名。
    #[test]
    fn an_offline_account_never_has_a_blank_name() {
        assert_eq!(StoredAccount::offline("   ").name, "Steve");
        assert_eq!(StoredAccount::offline(" 星星 ").name, "星星");
    }

    /// 手改坏的 api_root 不能原样拿去连：令牌会顺着明文地址走出去。
    #[test]
    fn a_hand_edited_api_root_has_to_look_like_a_server() {
        let text = r#"{"accounts":[{"uuid":"u","name":"n","access_token":"t",
            "api_root":"file:///etc/passwd","offline":false}]}"#;
        let store = AccountStore::from_json(text).unwrap();
        assert_eq!(store.accounts[0].api_root, None, "认不出的地址当没有");
    }

    /// 续期的提前量要撑得过一整个晚上。
    #[test]
    fn the_renewal_lead_covers_a_long_evening() {
        // 编译期就得成立：写死常量，别让它哪天被谁改回十分钟。
        const { assert!(RENEW_LEAD_SECS >= 3600) };
    }
}
