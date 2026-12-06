//! 微软账号登录（Microsoft Entra ID / MSA）。
//!
//! 两条路都实现，共用同一个出口（`MsaTokens`）：
//!
//! - **浏览器授权码 + PKCE**：默认路径。打开浏览器，用户登完跳回
//!   `http://localhost:<port>/callback`，我们收下 `code` 去换令牌。
//!   这是 HMCL 等启动器在用的方式，用户体验最好（不用手抄码）。
//! - **设备码**：兜底。用户在任意设备上打开 `microsoft.com/link`
//!   输入 8 位码。适合浏览器起不来、或远程连着的场景。
//!
//! PKCE 的 `code_challenge` 是 `BASE64URL(SHA256(verifier))`，所以这个
//! 模块依赖 [`crate::sha256`] 与 [`crate::codec`]。

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

use crate::codec::{base64url_nopad, urlencode};
use crate::json;
use crate::sha256;

use super::store::seconds_field;
use super::{AuthError, AuthErrorKind, Http, random_bytes};

const AUTHORIZE: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0/authorize";
const DEVICECODE: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0/devicecode";
const TOKEN: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0/token";
const DEVICE_CODE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// 设备码最长等多久（秒）。
///
/// 微软那边给的一般是 900 秒，但这个数字是**对方说了算**的：它写多少我们就
/// 阻塞多久，写个一天也不是没可能。而这段时间里线程一直占着，玩家看着的
/// 是一句不动的「等待中」。半小时够任何人慢慢抄完那八个字符了，再长就是白等。
const MAX_DEVICE_CODE_SECS: u64 = 30 * 60;

/// 设备码轮询里能容忍几次网络抖动。
///
/// 十几分钟里跨几十次网络请求，一次 DNS 打嗝就整体失败太脆了 —— 玩家只看到
/// 「登录失败」，其实什么都没坏。连续这么多次都连不上，才当它是真断了。
const MAX_NETWORK_MISSES: usize = 5;

/// 申请的权限：进 Xbox Live 必须的 `XboxLive.signin`；
/// `offline_access` 用来拿 refresh token，否则几小时后又要重登。
pub const SCOPE: &str = "XboxLive.signin offline_access";

/// 设备码登录的第一步返回。
///
/// `Debug` 手写：`device_code` 是换令牌的凭证，和密码同级 —— 派生出来的
/// 那份会在 `{:?}` 时把它整个吐进日志。`user_code` 相反，它就是要给人看的。
#[derive(Clone, PartialEq)]
pub struct DeviceCode {
    pub device_code: String,
    /// 给用户手抄的 8 位码，形如 `ABCD1234`。
    pub user_code: String,
    /// 让用户去输入的地址，通常 `https://microsoft.com/link`。
    pub verification_uri: String,
    /// 有效期（秒）。
    pub expires_in: u64,
    /// 两次轮询之间至少间隔多少秒。
    pub interval: u64,
    /// 微软给的整句提示，可直接展示给用户。
    pub message: String,
}

impl std::fmt::Debug for DeviceCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceCode")
            .field("device_code", &crate::redact::Masked(&self.device_code))
            .field("user_code", &self.user_code)
            .field("verification_uri", &self.verification_uri)
            .field("expires_in", &self.expires_in)
            .field("interval", &self.interval)
            .field("message", &self.message)
            .finish()
    }
}

/// 一组微软账号令牌。
///
/// `Debug` 手写：令牌只打长度。默认派生的那份会在 `{:?}` 时把令牌整个吐出来，
/// 而这类结构最常出现的地方恰恰是日志和错误链路。
#[derive(Clone, PartialEq)]
pub struct MsaTokens {
    pub access_token: String,
    /// 换新令牌用；某些情况下微软不给，那就只能重新登录。
    pub refresh_token: Option<String>,
    /// access token 有效期（秒）。
    pub expires_in: u64,
}

impl std::fmt::Debug for MsaTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MsaTokens")
            .field("access_token", &crate::redact::Masked(&self.access_token))
            .field(
                "refresh_token",
                &self.refresh_token.as_deref().map(crate::redact::mask),
            )
            .field("expires_in", &self.expires_in)
            .finish()
    }
}

/// 浏览器授权码流程的发起端。
///
/// `start` 先占住一个本地端口，`wait_for_code` 才真正等回调。分成两步
/// 是为了让 UI 能先把授权链接显示/打开，再进入阻塞等待。
pub struct BrowserLogin {
    listener: TcpListener,
    /// 授权页要跳回来的地址，必须与发往微软的 `redirect_uri` 完全一致。
    redirect_uri: String,
    /// 防 CSRF：回调里的 `state` 必须和发出去的一致。
    state: String,
    verifier: String,
    authorize_url: String,
}

impl BrowserLogin {
    /// 绑定本地回环端口并生成 PKCE 参数与授权链接。
    pub fn start(client_id: &str) -> Result<Self, AuthError> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| AuthError::network_message(format!("无法监听本地端口：{}", e)))?;
        let port = listener
            .local_addr()
            .map_err(|e| AuthError::network_message(format!("无法读取本地端口：{}", e)))?
            .port();

        let verifier = new_verifier();
        let challenge = challenge_for(&verifier);
        let state = base64url_nopad(&random_bytes(16));
        // 微软对 loopback 地址会忽略端口号，但路径必须与注册时一致。
        let redirect_uri = format!("http://localhost:{}/callback", port);
        let authorize_url = authorize_url(client_id, &redirect_uri, &state, &challenge);

        Ok(BrowserLogin {
            listener,
            redirect_uri,
            state,
            verifier,
            authorize_url,
        })
    }

    /// 用户需要打开的授权页地址。
    pub fn url(&self) -> &str {
        &self.authorize_url
    }

    /// 等浏览器跳回来，拿到授权码后换令牌。
    ///
    /// 超过 `timeout` 没等到就用 [`AuthErrorKind::Timeout`] 返回，
    /// 由调用方决定是重试还是改走设备码。
    pub fn wait(
        self,
        http: &dyn Http,
        client_id: &str,
        timeout: Duration,
    ) -> Result<MsaTokens, AuthError> {
        self.wait_cancellable(http, client_id, timeout, &crate::cancel::CancelToken::new())
    }

    /// 同 [`BrowserLogin::wait`]，但玩家能中途叫停。
    ///
    /// 等浏览器回来是**分钟级**的：玩家关了授权页、或者发现开错了账号，
    /// 不该被摁在那里等满五分钟。`cancel` 每 100 ms 看一眼，置位就返回
    /// [`AuthErrorKind::Cancelled`]。
    pub fn wait_cancellable(
        self,
        http: &dyn Http,
        client_id: &str,
        timeout: Duration,
        cancel: &crate::cancel::CancelToken,
    ) -> Result<MsaTokens, AuthError> {
        let code = self.wait_for_code(timeout, cancel)?;
        exchange_code(http, client_id, &code, &self.redirect_uri, &self.verifier)
    }

    /// 只等回调、换出授权码。
    fn wait_for_code(
        &self,
        timeout: Duration,
        cancel: &crate::cancel::CancelToken,
    ) -> Result<String, AuthError> {
        let deadline = Instant::now() + timeout;
        self.listener
            .set_nonblocking(true)
            .map_err(|e| AuthError::network_message(format!("无法设置监听超时：{}", e)))?;

        loop {
            if cancel.is_cancelled() {
                return Err(AuthError::new(
                    AuthErrorKind::Cancelled,
                    "已取消登录",
                    String::new(),
                ));
            }
            if Instant::now() >= deadline {
                return Err(AuthError::new(
                    AuthErrorKind::Timeout,
                    "等待浏览器回调超时",
                    String::new(),
                ));
            }

            match self.listener.accept() {
                Ok((stream, _)) => {
                    // 浏览器偶尔会顺手请求 /favicon.ico，不是我们等的那一跳。
                    if let Some(result) = handle_callback(stream, &self.state, cancel, deadline) {
                        return result;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(e) => return Err(AuthError::network_message(format!("等待回调失败：{}", e))),
            }
        }
    }
}

/// 一次回调的处理结果。
///
/// 分出 `Ignored` 是为了「别让旁人把登录打断」：回环端口是本机谁都能连的，
/// 一个不相干的进程（或者一个乱点的网页）发一条 `?error=access_denied`
/// 就能让这次登录直接失败。可它连 `state` 都拿不到，本来就没资格替用户
/// 做决定 —— 所以**先验 state**，对不上的只回 400、继续等真回调。
enum Callback {
    /// 拿到授权码，可以往下换令牌了。
    Code(String),
    /// 是我们这一轮的回调，但对方明确拒绝或报错。
    Refused(AuthError),
    /// 不是这一轮的回调（state 缺失或不匹配），当作没发生。
    Ignored,
}

/// 读一次请求头最多花多久。
///
/// `set_read_timeout` 管的是**每一次** read，不是整条连接：对面慢吞吞地隔
/// 4 秒发一个字节，就能把这里拖上几分钟，期间既不看取消、也不看总期限。
/// 读超时缩短到这个量级、再把总期限捏在自己手里，才有意义。
const HEAD_READ_TIMEOUT: Duration = Duration::from_millis(300);

/// 一条回调连接最多占用多少时间。
///
/// 读超时只管「每一次 read」，管不住「对面一直不说话」：浏览器偶尔会顺手
/// 开一条空闲的预连接 socket，本机别的进程也可以只连不发。这样的连接一旦
/// 先被 accept，单线程的循环就会一直读它，真正的回调在 backlog 里排队 ——
/// 比把读超时改短之前还糟（那会儿一条连接最多也只占 5 秒）。
///
/// 所以每条连接自己带一个上限：到点就丢掉它、回去 accept 下一条。取它和
/// 整次登录 deadline 里更早的那个，别为了等一条慢连接把总时限撑破。
const CONNECTION_BUDGET: Duration = Duration::from_secs(3);

/// 处理一次回调连接。不是 `/callback`、或者 state 对不上，就返回 `None`（继续等）。
///
/// `deadline` 与 `cancel` 都只是用来「别被一条慢连接拖住」：到点、或被叫停，
/// 就当作这次连接没来过（`None`），让外层的循环去决定是超时还是取消。
fn handle_callback(
    mut stream: TcpStream,
    expected_state: &str,
    cancel: &crate::cancel::CancelToken,
    deadline: Instant,
) -> Option<Result<String, AuthError>> {
    let _ = stream.set_read_timeout(Some(HEAD_READ_TIMEOUT));

    // 这一条连接自己的期限：整次登录的 deadline 与「3 秒」里更早的那个。
    let conn_deadline = deadline.min(Instant::now() + CONNECTION_BUDGET);

    // 只读请求头：授权码在请求行里。
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 1024];
    loop {
        // 是 `WouldBlock` / `TimedOut` 也别急着放弃连接：对面可能只是慢。
        // 真正决定走不走的，是这一条连接的期限和取消信号。
        if cancel.is_cancelled() || Instant::now() >= conn_deadline {
            let _ = respond(&mut stream, 408, "Request Timeout");
            return None;
        }
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
                if buf.len() > 16 * 1024 {
                    break;
                }
            }
            // 睡一小下再问：accept 出来的 socket 在 Windows 上会继承监听套接字的
            // 非阻塞状态，不睡就是原地空转，把核吃满还读不出来。
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => break,
        }
    }

    let text = String::from_utf8_lossy(&buf);
    let request_line = text.lines().next().unwrap_or("");
    let target = request_line.split_whitespace().nth(1).unwrap_or("");
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path, query),
        None => (target, ""),
    };

    if path != "/callback" {
        let _ = respond(&mut stream, 404, "Not Found");
        return None;
    }

    match read_callback(query, expected_state) {
        Callback::Code(code) => {
            let _ = respond(&mut stream, 200, success_page());
            Some(Ok(code))
        }
        Callback::Refused(err) => {
            let _ = respond(&mut stream, 400, failure_page());
            Some(Err(err))
        }
        // state 对不上：只回 400，然后**继续等**。
        //
        // 这一条挡的是「谁都来插一脚」：临时端口是本机可连的，随手一条
        // `?error=access_denied` 就能把玩家正等着的那次登录掐掉。而真的
        // 浏览器回调一定带着我们发出去的 state —— 它就在授权链接里。
        Callback::Ignored => {
            let _ = respond(&mut stream, 400, failure_page());
            None
        }
    }
}

/// 从回调的查询串里取出授权码，并校验 `state`。
///
/// 顺序是有讲究的：**先验 state，再看 error**。反过来的话，任何探到这个
/// 临时端口的进程发一条 `?error=access_denied` 就能把登录掐掉 —— 而它连
/// `state` 都没有，本来就不该有话语权。授权码本身有 PKCE + state 护着，
/// 偷不走；能被动手脚的只有「这次登录要不要继续」。
pub fn parse_callback(query: &str, expected_state: &str) -> Result<String, AuthError> {
    match read_callback(query, expected_state) {
        Callback::Code(code) => Ok(code),
        Callback::Refused(err) => Err(err),
        Callback::Ignored => Err(AuthError::protocol("回调的 state 不匹配，可能被伪造")),
    }
}

/// [`parse_callback`] 的本体：多一种「根本不该理它」的结果。
fn read_callback(query: &str, expected_state: &str) -> Callback {
    let pairs = crate::codec::parse_form(query);
    let get = |key: &str| -> Option<&str> {
        pairs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    };

    // 第一件事永远是认人：state 对不上就不是我们的回调，后面写什么都别信。
    match get("state") {
        Some(state) if state == expected_state => {}
        _ => return Callback::Ignored,
    }

    if let Some(error) = get("error") {
        let description = get("error_description").unwrap_or("");
        if error == "access_denied" {
            return Callback::Refused(AuthError::new(
                AuthErrorKind::Cancelled,
                "用户取消了登录",
                description.to_string(),
            ));
        }
        return Callback::Refused(AuthError::new(
            AuthErrorKind::Http,
            format!("授权失败：{}", error),
            description.to_string(),
        ));
    }

    match get("code") {
        Some(code) => Callback::Code(code.to_string()),
        // state 是我们的、却没带码：真的回调坏了，别让玩家一直等下去。
        None => Callback::Refused(AuthError::protocol("回调里没有授权码")),
    }
}

fn respond(stream: &mut TcpStream, status: u16, body: &str) -> std::io::Result<()> {
    let reason = if status == 200 { "OK" } else { "Bad Request" };
    let bytes = body.as_bytes();
    write!(
        stream,
        "HTTP/1.1 {} {}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        status,
        reason,
        bytes.len()
    )?;
    stream.write_all(bytes)?;
    stream.flush()
}

fn success_page() -> &'static str {
    "<!doctype html><meta charset=\"utf-8\"><title>登录成功</title>\
     <body style=\"font-family:system-ui;text-align:center;padding-top:15vh\">\
     <h1>登录成功</h1><p>可以关闭这个页面，回到启动器了。</p></body>"
}

fn failure_page() -> &'static str {
    "<!doctype html><meta charset=\"utf-8\"><title>登录未完成</title>\
     <body style=\"font-family:system-ui;text-align:center;padding-top:15vh\">\
     <h1>登录未完成</h1><p>请回到启动器查看原因，然后重试。</p></body>"
}

/// 生成 PKCE 的 `code_verifier`：32 字节随机数的 base64url，43 个字符，
/// 在 RFC 7636 允许的 43–128 之间。
pub fn new_verifier() -> String {
    base64url_nopad(&random_bytes(32))
}

/// `code_verifier` → `code_challenge`（S256）。
pub fn challenge_for(verifier: &str) -> String {
    base64url_nopad(&sha256::sha256(verifier.as_bytes()))
}

/// 拼授权页地址。
pub fn authorize_url(client_id: &str, redirect_uri: &str, state: &str, challenge: &str) -> String {
    format!(
        "{}?client_id={}&response_type=code&redirect_uri={}&scope={}&state={}\
         &code_challenge={}&code_challenge_method=S256&prompt=select_account",
        AUTHORIZE,
        urlencode(client_id),
        urlencode(redirect_uri),
        urlencode(SCOPE),
        urlencode(state),
        urlencode(challenge),
    )
}

/// 用默认浏览器打开授权页。
///
/// 注意不能用 `cmd /c start`：那个会把 URL 里未转义的 `&` 当成命令分隔符，
/// 把后面的查询参数丢掉。`rundll32` 不经过 cmd，最稳。
///
/// 设备码的 `verification_uri` 是**服务器回给我们的**，不是我们自己拼的；
/// 它要是写着 `file:///...`，`rundll32 url.dll` 就会照着去开那个文件。
/// 所以先过一遍 [`crate::transport::is_openable_url`]：只认 https，回环地址
/// 额外认 http（本地调试的假授权页就是这么跑的）。
pub fn open_browser(url: &str) -> Result<(), AuthError> {
    // 交出去的必须是这里检查过的同一串（首尾空白之类会被规整掉）。
    let Some(url) = crate::transport::openable_url(url) else {
        return Err(AuthError::new(
            AuthErrorKind::Protocol,
            format!("这个地址不是网页，没有打开：{}", url),
            String::new(),
        ));
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new(crate::sysbin::system32_exe("rundll32"));
        c.arg("url.dll,FileProtocolHandler").arg(url);
        c
    };

    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    };

    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };

    cmd.spawn()
        .map(|_| ())
        .map_err(|e| AuthError::network_message(format!("无法打开浏览器：{}", e)))
}

/// 这个地址像不像微软自己的登录页。
///
/// 设备码的 `verification_uri` 是服务器给的，而我们会替玩家打开它。微软正常回的
/// 是 `microsoft.com` / `microsoftonline.com` 底下的页面；别的域名（被中间人改过、
/// 或者对面换了登录域名）就只显示、不自动开 —— 玩家仍能自己点那个链接。
///
/// 这不是防线，是一层「别替玩家按下回车」的克制：`open_browser` 那关已经把
/// 协议限死在 https。回环地址放行，本地调试的假授权页就在那儿跑。
pub fn looks_like_microsoft_login(url: &str) -> bool {
    if crate::transport::is_loopback_url(url) {
        return true;
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    // 去掉 userinfo、端口和后面的路径：host 里带 `@` 的地址一律不认
    let Some(authority) = rest.split(['/', '?', '#']).next() else {
        return false;
    };
    if authority.contains('@') {
        return false;
    }
    let host = authority
        .split(':')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    const SUFFIXES: &[&str] = &["microsoft.com", "microsoftonline.com", "live.com", "aka.ms"];
    SUFFIXES
        .iter()
        .any(|suffix| host == *suffix || host.ends_with(&format!(".{}", suffix)))
}

/// 申请设备码。
pub fn request_device_code(http: &dyn Http, client_id: &str) -> Result<DeviceCode, AuthError> {
    let resp = http
        .post_form(DEVICECODE, &[("client_id", client_id), ("scope", SCOPE)])
        .map_err(AuthError::network)?;
    if !resp.is_success() {
        return Err(AuthError::http_at("申请设备码", resp.status, &resp.body));
    }

    let json = parse_json(&resp.body)?;
    let field = |name: &str| -> Result<String, AuthError> {
        json.get(name)
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .ok_or_else(|| AuthError::protocol(format!("设备码响应里没有 {}", name)))
    };

    Ok(DeviceCode {
        device_code: field("device_code")?,
        user_code: field("user_code")?,
        verification_uri: field("verification_uri")?,
        expires_in: seconds_field(json.get("expires_in"), 900).min(MAX_DEVICE_CODE_SECS),
        interval: seconds_field(json.get("interval"), 5).max(1),
        message: json
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
    })
}

/// 轮询一次设备码。
///
/// 用户还没授权时微软返回 400 + `authorization_pending`，这不是错误，
/// 对应 [`AuthErrorKind::Pending`]，调用方睡一会儿再来。
pub fn poll_device_code_once(
    http: &dyn Http,
    client_id: &str,
    code: &DeviceCode,
) -> Result<MsaTokens, AuthError> {
    let resp = http
        .post_form(
            TOKEN,
            &[
                ("grant_type", DEVICE_CODE_GRANT),
                ("device_code", &code.device_code),
                ("client_id", client_id),
            ],
        )
        .map_err(AuthError::network)?;

    if !resp.is_success() {
        return Err(AuthError::http_at("换取微软令牌", resp.status, &resp.body));
    }
    parse_tokens(&resp.body)
}

/// 一直轮询到用户授权、超时或出错。
///
/// 设备码的有效期由微软给（`expires_in`），期间 `authorization_pending`
/// 是常态；收到 `slow_down` 要把间隔加 5 秒（RFC 8628 的要求）。
pub fn wait_for_device_code(
    http: &dyn Http,
    client_id: &str,
    code: &DeviceCode,
) -> Result<MsaTokens, AuthError> {
    wait_for_device_code_cancellable(http, client_id, code, &crate::cancel::CancelToken::new())
}

/// 同 [`wait_for_device_code`]，但玩家能中途叫停、网络抖动也不至于一击致命。
///
/// 这一段是**分钟级**的：设备码有效期十几分钟，期间每 5 秒问一次微软。
/// 两个细节值得留意 ——
///
/// - 每次 `sleep` 都是分片睡的：一口气睡 5 秒的话，玩家按了取消还得等它
///   睡完才停，界面上看着就是「按了没反应」。
/// - 网络类错误容忍 [`MAX_NETWORK_MISSES`] 次：十几分钟里几十次请求，
///   一次 DNS 打嗝就整体失败太脆了。`authorization_pending` 之外的其他
///   错误（授权被拒、令牌过期）仍然立刻返回。
pub fn wait_for_device_code_cancellable(
    http: &dyn Http,
    client_id: &str,
    code: &DeviceCode,
    cancel: &crate::cancel::CancelToken,
) -> Result<MsaTokens, AuthError> {
    let deadline = Instant::now() + Duration::from_secs(code.expires_in);
    let mut interval = code.interval;
    let mut misses = 0usize;

    loop {
        if cancel.is_cancelled() {
            return Err(AuthError::new(
                AuthErrorKind::Cancelled,
                "已取消登录",
                String::new(),
            ));
        }
        if Instant::now() >= deadline {
            return Err(AuthError::new(
                AuthErrorKind::Expired,
                "设备码已过期，请重新开始登录",
                String::new(),
            ));
        }

        match poll_device_code_once(http, client_id, code) {
            Ok(tokens) => return Ok(tokens),
            Err(e) if e.kind == AuthErrorKind::Pending => {
                misses = 0;
                if sleep_unless_cancelled(interval, cancel) {
                    return Err(cancelled());
                }
            }
            Err(e) if e.kind == AuthErrorKind::SlowDown => {
                misses = 0;
                interval += 5;
                if sleep_unless_cancelled(interval, cancel) {
                    return Err(cancelled());
                }
            }
            Err(e) if e.kind == AuthErrorKind::Network => {
                misses += 1;
                if misses > MAX_NETWORK_MISSES {
                    return Err(e);
                }
                crate::logging::warn(format!("设备码轮询掉线（第 {} 次），稍后再问", misses));
                if sleep_unless_cancelled(interval, cancel) {
                    return Err(cancelled());
                }
            }
            Err(e) => return Err(e),
        }
    }
}

/// 「玩家按了取消」这个错误，两处都要造，抽出来免得写两遍。
fn cancelled() -> AuthError {
    AuthError::new(AuthErrorKind::Cancelled, "已取消登录", String::new())
}

/// 睡 `secs` 秒，但每秒醒一次看有没有被取消；被取消就返回 `true`。
fn sleep_unless_cancelled(secs: u64, cancel: &crate::cancel::CancelToken) -> bool {
    for _ in 0..secs.max(1) {
        if cancel.is_cancelled() {
            return true;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    cancel.is_cancelled()
}

/// 用授权码换令牌（浏览器流程的最后一步）。
pub fn exchange_code(
    http: &dyn Http,
    client_id: &str,
    code: &str,
    redirect_uri: &str,
    verifier: &str,
) -> Result<MsaTokens, AuthError> {
    let resp = http
        .post_form(
            TOKEN,
            &[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", redirect_uri),
                ("client_id", client_id),
                ("code_verifier", verifier),
            ],
        )
        .map_err(AuthError::network)?;

    if !resp.is_success() {
        return Err(AuthError::http_at(
            "用授权码换令牌",
            resp.status,
            &resp.body,
        ));
    }
    parse_tokens(&resp.body)
}

/// 用 refresh token 换新的一对令牌。
pub fn refresh(
    http: &dyn Http,
    client_id: &str,
    refresh_token: &str,
) -> Result<MsaTokens, AuthError> {
    let resp = http
        .post_form(
            TOKEN,
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token),
                ("client_id", client_id),
                ("scope", SCOPE),
            ],
        )
        .map_err(AuthError::network)?;

    if !resp.is_success() {
        return Err(AuthError::http_at("续期微软令牌", resp.status, &resp.body));
    }
    parse_tokens(&resp.body)
}

fn parse_tokens(body: &str) -> Result<MsaTokens, AuthError> {
    let json = parse_json(body)?;
    let access_token = json
        .get("access_token")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AuthError::protocol("令牌响应里没有 access_token"))?;

    Ok(MsaTokens {
        access_token: access_token.to_string(),
        refresh_token: json
            .get("refresh_token")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        expires_in: seconds_field(json.get("expires_in"), 3600),
    })
}

fn parse_json(body: &str) -> Result<json::Json, AuthError> {
    json::parse(body).map_err(|e| AuthError::protocol(format!("响应不是合法 JSON：{}", e)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::testutil::MockHttp;
    use crate::transport::HttpResponse;

    fn ok(body: &str) -> HttpResponse {
        HttpResponse {
            status: 200,
            body: body.to_string(),
        }
    }

    /// 微软那句「用户还没授权」。
    fn pending() -> HttpResponse {
        HttpResponse {
            status: 400,
            body: r#"{"error":"authorization_pending"}"#.to_string(),
        }
    }

    #[test]
    fn verifier_and_challenge_are_pkce_shaped() {
        let verifier = new_verifier();
        // base64url 无填充，32 字节 → 43 个字符
        assert_eq!(verifier.len(), 43);
        assert!(
            verifier
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        );

        let challenge = challenge_for(&verifier);
        assert_eq!(challenge.len(), 43);
        // S256 的固定向量：challenge 必须是 SHA-256 的 base64url
        let expected = base64url_nopad(&sha256::sha256(verifier.as_bytes()));
        assert_eq!(challenge, expected);
        assert_ne!(challenge, verifier);
    }

    /// RFC 7636 附录 B 的官方向量：两端算法任一改动都会被这条钉住。
    #[test]
    fn the_rfc_7636_appendix_b_vector_comes_out_right() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(
            challenge_for(verifier),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    /// 两次生成的 verifier 不能一样：一样就等于没有 PKCE。
    #[test]
    fn two_verifiers_are_never_the_same() {
        let a = new_verifier();
        let b = new_verifier();
        assert_ne!(a, b);
        // 也别只是末尾一个字符不同（随机数没喂进去时的典型症状）
        assert!(a.chars().zip(b.chars()).filter(|(x, y)| x != y).count() > 4);
    }

    /// `slow_down` 要把间隔加 5 秒 —— 而且在真的退避之后再问，不能原地狂打。
    #[test]
    fn slow_down_widens_the_interval_and_keeps_waiting() {
        let mock = MockHttp::new(vec![
            HttpResponse {
                status: 400,
                body: r#"{"error":"slow_down"}"#.to_string(),
            },
            pending(),
            ok(r#"{"access_token":"at","refresh_token":"rt","expires_in":3600}"#),
        ]);
        let code = DeviceCode {
            device_code: "dc".to_string(),
            user_code: "uc".to_string(),
            verification_uri: "https://example.invalid".to_string(),
            expires_in: 30,
            // 间隔给 0 秒：否则这条测试要真睡 5 秒以上
            interval: 0,
            message: String::new(),
        };
        let tokens =
            wait_for_device_code_cancellable(&mock, "c", &code, &crate::cancel::CancelToken::new())
                .unwrap();
        assert_eq!(tokens.access_token, "at");
        assert_eq!(mock.log.borrow().len(), 3, "slow_down 之后要接着问");
    }

    #[test]
    fn scope_requests_signin_and_offline_access() {
        assert!(SCOPE.contains("XboxLive.signin"));
        assert!(SCOPE.contains("offline_access"));
    }

    #[test]
    fn authorize_url_carries_all_required_parameters() {
        let url = authorize_url(
            "client-1",
            "http://localhost:8080/callback",
            "state-1",
            "challenge-1",
        );
        assert!(url.starts_with(AUTHORIZE));
        assert!(url.contains("client_id=client-1"));
        assert!(url.contains("response_type=code"));
        assert!(url.contains("redirect_uri=http%3A%2F%2Flocalhost%3A8080%2Fcallback"));
        assert!(url.contains("scope=XboxLive.signin%20offline_access"));
        assert!(url.contains("code_challenge=challenge-1"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains("prompt=select_account"));
        assert!(url.contains("state=state-1"));
    }

    #[test]
    fn only_a_microsoft_page_is_opened_for_you() {
        for good in [
            "https://microsoft.com/link",
            "https://www.microsoft.com/link",
            "https://login.microsoftonline.com/common/oauth2/deviceauth",
            "https://login.live.com/oauth20_remoteconnect.srf",
            "https://aka.ms/devicelogin",
            "http://127.0.0.1:8731/link",
        ] {
            assert!(looks_like_microsoft_login(good), "{} 该放行", good);
        }
        for bad in [
            "https://evil.example/link",
            // 看着像，其实不是：`microsoft.com` 后面还有别的域
            "https://microsoft.com.evil.example/link",
            "https://notmicrosoft.com/link",
            // userinfo 把真主机藏在后面
            "https://microsoft.com@evil.example/link",
            "http://microsoft.com/link",
            "file:///C:/Windows/System32/calc.exe",
            "",
        ] {
            assert!(!looks_like_microsoft_login(bad), "{} 不该自动打开", bad);
        }
    }

    #[test]
    fn device_code_is_parsed() {
        let mock = MockHttp::new(vec![ok(
            r#"{"device_code":"dev-1","user_code":"ABCD1234","verification_uri":"https://microsoft.com/link","expires_in":900,"interval":5,"message":"去这个网站输码"}"#,
        )]);
        let code = request_device_code(&mock, "client-1").unwrap();
        assert_eq!(code.device_code, "dev-1");
        assert_eq!(code.user_code, "ABCD1234");
        assert_eq!(code.expires_in, 900);
        assert_eq!(code.interval, 5);
        assert!(code.message.contains("网站"));

        let log = mock.log.borrow();
        assert_eq!(log[0].1, DEVICECODE);
        assert!(log[0].2.contains("client_id=client-1"));
        assert!(log[0].2.contains("scope=XboxLive.signin%20offline_access"));
    }

    #[test]
    fn pending_is_not_an_error_but_a_kind() {
        let mock = MockHttp::new(vec![HttpResponse {
            status: 400,
            body: r#"{"error":"authorization_pending","error_description":"..."}"#.to_string(),
        }]);
        let code = DeviceCode {
            device_code: "dev".to_string(),
            user_code: "U".to_string(),
            verification_uri: "v".to_string(),
            expires_in: 900,
            interval: 1,
            message: String::new(),
        };
        let err = poll_device_code_once(&mock, "c", &code).unwrap_err();
        assert_eq!(err.kind, AuthErrorKind::Pending);
    }

    #[test]
    fn token_response_is_parsed() {
        let mock = MockHttp::new(vec![ok(
            r#"{"access_token":"at","refresh_token":"rt","expires_in":3599}"#,
        )]);
        let code = DeviceCode {
            device_code: "dev".to_string(),
            user_code: "U".to_string(),
            verification_uri: "v".to_string(),
            expires_in: 900,
            interval: 1,
            message: String::new(),
        };
        let tokens = poll_device_code_once(&mock, "c", &code).unwrap();
        assert_eq!(tokens.access_token, "at");
        assert_eq!(tokens.refresh_token.as_deref(), Some("rt"));
        assert_eq!(tokens.expires_in, 3599);
    }

    #[test]
    fn exchange_code_sends_verifier() {
        let mock = MockHttp::new(vec![ok(r#"{"access_token":"at","expires_in":3600}"#)]);
        let tokens =
            exchange_code(&mock, "c", "the-code", "http://localhost:1/callback", "v").unwrap();
        assert_eq!(tokens.access_token, "at");
        assert!(tokens.refresh_token.is_none());

        let body = &mock.log.borrow()[0].2;
        assert!(body.contains("grant_type=authorization_code"));
        assert!(body.contains("code=the-code"));
        assert!(body.contains("code_verifier=v"));
        assert!(body.contains("client_id=c"));
    }

    #[test]
    fn refresh_sends_refresh_token_grant() {
        let mock = MockHttp::new(vec![ok(r#"{"access_token":"at2","expires_in":3600}"#)]);
        let tokens = refresh(&mock, "c", "rt").unwrap();
        assert_eq!(tokens.access_token, "at2");
        assert!(mock.log.borrow()[0].2.contains("grant_type=refresh_token"));
        assert!(mock.log.borrow()[0].2.contains("refresh_token=rt"));
    }

    #[test]
    fn callback_requires_matching_state() {
        assert!(parse_callback("code=abc&state=s1", "s1").is_ok());
        let err = parse_callback("code=abc&state=s2", "s1").unwrap_err();
        assert_eq!(err.kind, AuthErrorKind::Protocol);
        assert!(err.detail.contains("state"));
    }

    #[test]
    fn callback_access_denied_is_cancelled() {
        let err =
            parse_callback("error=access_denied&error_description=no&state=s", "s").unwrap_err();
        assert_eq!(err.kind, AuthErrorKind::Cancelled);
    }

    #[test]
    fn a_stranger_cannot_cancel_the_login_without_the_state() {
        // 回环端口本机谁都能连。一条没有 state 的 access_denied 只是噪音，
        // 不该把玩家正等着的那次登录掐掉。
        let err = parse_callback("error=access_denied", "s").unwrap_err();
        assert_eq!(err.kind, AuthErrorKind::Protocol, "没有 state 该当噪音");

        // 带着错的 state 也一样：它连认人都没过，说的话不算数。
        let err = parse_callback("error=access_denied&state=wrong", "s").unwrap_err();
        assert_eq!(err.kind, AuthErrorKind::Protocol);
    }

    #[test]
    fn a_connection_without_the_right_state_does_not_end_the_wait() {
        let login = BrowserLogin::start("client-1").unwrap();
        let url = login.url().to_string();
        let state = url
            .split("state=")
            .nth(1)
            .unwrap()
            .split('&')
            .next()
            .unwrap()
            .to_string();
        let port: u16 = url
            .split("redirect_uri=http%3A%2F%2Flocalhost%3A")
            .nth(1)
            .unwrap()
            .split('%')
            .next()
            .unwrap()
            .parse()
            .unwrap();

        // 先让一个「不速之客」连上来，发一条没有 state 的取消。
        let intruder = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            let request = "GET /callback?error=access_denied HTTP/1.1\r\nHost: localhost\r\n\r\n";
            stream.write_all(request.as_bytes()).unwrap();
            let mut response = String::new();
            let _ = stream.read_to_string(&mut response);
            response
        });

        // 再让真浏览器带着 state 回来。
        let real = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            let request = format!(
                "GET /callback?code=the-code&state={} HTTP/1.1\r\nHost: localhost\r\n\r\n",
                state
            );
            stream.write_all(request.as_bytes()).unwrap();
            let mut response = String::new();
            let _ = stream.read_to_string(&mut response);
            response
        });

        let mock = MockHttp::new(vec![ok(r#"{"access_token":"at","expires_in":3600}"#)]);
        let tokens = login
            .wait(&mock, "client-1", Duration::from_secs(5))
            .expect("陌生人的一条噪音不该把登录打断");
        assert_eq!(tokens.access_token, "at");

        let noise = intruder.join().unwrap();
        assert!(
            noise.starts_with("HTTP/1.1 400"),
            "该回 400，实际：{}",
            noise
        );
        let ok = real.join().unwrap();
        assert!(ok.starts_with("HTTP/1.1 200"));
    }

    /// 起一个假的「浏览器」连上回环端口，验证整条回调 → 换码链路。
    #[test]
    fn browser_login_completes_loopback_handshake() {
        let login = BrowserLogin::start("client-1").unwrap();
        let url = login.url().to_string();
        // 从授权链接里取出 state，模拟浏览器原样带回
        let state = url
            .split("state=")
            .nth(1)
            .unwrap()
            .split('&')
            .next()
            .unwrap()
            .to_string();
        let port: u16 = url
            .split("redirect_uri=http%3A%2F%2Flocalhost%3A")
            .nth(1)
            .unwrap()
            .split('%')
            .next()
            .unwrap()
            .parse()
            .unwrap();

        let fake_browser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            let request = format!(
                "GET /callback?code=the-code&state={} HTTP/1.1\r\nHost: localhost\r\n\r\n",
                state
            );
            stream.write_all(request.as_bytes()).unwrap();
            let mut response = String::new();
            let _ = stream.read_to_string(&mut response);
            response
        });

        let mock = MockHttp::new(vec![ok(r#"{"access_token":"at","expires_in":3600}"#)]);
        let tokens = login
            .wait(&mock, "client-1", Duration::from_secs(5))
            .unwrap();
        assert_eq!(tokens.access_token, "at");

        let response = fake_browser.join().unwrap();
        assert!(response.starts_with("HTTP/1.1 200"));
        assert!(response.contains("登录成功"));
        assert!(mock.log.borrow()[0].2.contains("code=the-code"));
    }

    #[test]
    fn a_device_code_never_shows_up_in_a_debug_dump() {
        let code = DeviceCode {
            device_code: "super-secret-device-code".to_string(),
            user_code: "ABCD1234".to_string(),
            verification_uri: "https://microsoft.com/link".to_string(),
            expires_in: 900,
            interval: 5,
            message: String::new(),
        };
        let text = format!("{:?}", code);
        // 这份凭证和密码同级：日志、错误链路里都不该出现。
        assert!(
            !text.contains("super-secret-device-code"),
            "设备码不该出现在 Debug 里：{}",
            text
        );
        // 给人抄的那个码相反，它就是要看得见。
        assert!(text.contains("ABCD1234"));
    }

    #[test]
    fn a_device_code_wait_can_be_cancelled() {
        let code = DeviceCode {
            device_code: "dev".to_string(),
            user_code: "ABCD1234".to_string(),
            verification_uri: "https://microsoft.com/link".to_string(),
            expires_in: 900,
            // 间隔给得很大：取消要是不生效，这条测试会挂满 60 秒才失败。
            interval: 60,
            message: String::new(),
        };
        let cancel = crate::cancel::CancelToken::new();
        let trigger = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            trigger.cancel();
        });

        // 第一跳就是 `authorization_pending`，之后该去睡 60 秒 ——
        // 取消要能把这一觉打断。
        let mock = MockHttp::new(vec![pending(), pending(), pending()]);
        let started = Instant::now();
        let err = wait_for_device_code_cancellable(&mock, "c", &code, &cancel).unwrap_err();
        assert_eq!(err.kind, AuthErrorKind::Cancelled);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "取消之后还在傻睡：{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_couple_of_network_misses_do_not_kill_the_wait() {
        let code = DeviceCode {
            device_code: "dev".to_string(),
            user_code: "ABCD1234".to_string(),
            verification_uri: "https://microsoft.com/link".to_string(),
            expires_in: 900,
            interval: 1,
            message: String::new(),
        };
        // 中间两次断线，之后照常拿到令牌：十几分钟的等待不该被一次打嗝毁掉。
        let mock = MockHttp::with_faults(vec![
            Err("连不上".to_string()),
            Ok(pending()),
            Err("又连不上".to_string()),
            Ok(ok(
                r#"{"access_token":"at","refresh_token":"rt","expires_in":3600}"#,
            )),
        ]);
        let tokens = wait_for_device_code(&mock, "c", &code).expect("掉两次线也该等到");
        assert_eq!(tokens.access_token, "at");
    }

    #[test]
    fn a_device_code_never_waits_longer_than_half_an_hour() {
        // 有效期是对方说了算的：它写一天我们也照等，线程就白占一天。
        let mock = MockHttp::new(vec![ok(
            r#"{"device_code":"d","user_code":"U","verification_uri":"https://x","expires_in":86400}"#,
        )]);
        let code = request_device_code(&mock, "c").unwrap();
        assert_eq!(code.expires_in, MAX_DEVICE_CODE_SECS);
    }

    /// 一条只连不发的空闲连接，不能把真正的回调堵在队列里。
    ///
    /// 浏览器偶尔会开一条预连接就搁着；本机别的进程也能这么干。读超时管的是
    /// 「每一次 read」，对面一个字都不发时它就一直睡下去，单线程的 accept 循环
    /// 于是卡在这条连接上 —— 真正的回调在 backlog 里等着，直到整次登录超时。
    #[test]
    fn an_idle_connection_does_not_hold_the_callback_hostage() {
        let login = BrowserLogin::start("client-1").unwrap();
        let url = login.url().to_string();
        let state = url
            .split("state=")
            .nth(1)
            .unwrap()
            .split('&')
            .next()
            .unwrap()
            .to_string();
        let port: u16 = url
            .split("redirect_uri=http%3A%2F%2Flocalhost%3A")
            .nth(1)
            .unwrap()
            .split('%')
            .next()
            .unwrap()
            .parse()
            .unwrap();

        // 先占住一条连接，一个字节都不发，也不关。
        let idle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            // 保持 6 秒：比单条连接的期限长，比整次登录的期限短。
            std::thread::sleep(Duration::from_secs(6));
            drop(stream);
        });

        // 真回调在它后面进来。
        let real = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            let request = format!(
                "GET /callback?code=the-code&state={} HTTP/1.1\r\nHost: localhost\r\n\r\n",
                state
            );
            stream.write_all(request.as_bytes()).unwrap();
            let mut response = String::new();
            let _ = stream.read_to_string(&mut response);
            response
        });

        let mock = MockHttp::new(vec![ok(r#"{"access_token":"at","expires_in":3600}"#)]);
        let started = Instant::now();
        let tokens = login
            .wait(&mock, "client-1", Duration::from_secs(15))
            .expect("空闲连接不该让登录等满总时限");
        assert_eq!(tokens.access_token, "at");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "等了 {:?}，说明还卡在那条空闲连接上",
            started.elapsed()
        );

        let ok = real.join().unwrap();
        assert!(ok.starts_with("HTTP/1.1 200"));
        idle.join().unwrap();
    }
    #[test]
    fn browser_login_times_out() {
        let login = BrowserLogin::start("client-1").unwrap();
        let mock = MockHttp::new(Vec::new());
        let err = login
            .wait(&mock, "client-1", Duration::from_millis(50))
            .unwrap_err();
        assert_eq!(err.kind, AuthErrorKind::Timeout);
    }
}
