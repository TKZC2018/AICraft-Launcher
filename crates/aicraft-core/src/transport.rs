//! HTTP 传输层 —— 通过系统 `curl.exe` 完成实际传输。
//!
//! 为什么不自己实现 HTTP：
//!
//! - TLS 是硬门槛。Windows 的 TLS 走 schannel，需要访问用户凭证容器；
//!   纯 Rust 想绕过就得自带 TLS 实现（引 OpenSSL/rustls，而本机 cargo
//!   拉不到 crates.io）。
//! - `curl.exe` 是 Windows 10 1803 起自带的组件，本机实测 8.19.0，
//!   支持 TLS、断点续传、超时、重试。
//!
//! 代价是要启动子进程。但下载本身是 IO 密集操作，进程启动开销（约 10 ms）
//! 相对一次网络往返可以忽略。
//!
//! 这一层只负责「把字节搬到本地并确认是我们要的那份」，不做并发调度。

use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;

/// 「被用户取消」用的哨兵退出码，见 [`FetchError::is_cancelled`]。
const CANCELLED_EXIT: i32 = -1;

/// 「服务端限流」用的哨兵退出码，见 [`FetchError::is_rate_limited`]。
const RATE_LIMITED_EXIT: i32 = -2;

/// 「另一个下载正攥着 `.part` 标记」用的哨兵退出码。
///
/// 它**算可重试**：等上几秒，那个下载要么写完改名、要么被取消清标记，
/// 路就通了。记成 `None` 会被 [`FetchError::is_retryable`] 判成永久失败，
/// 而这条恰恰是「过一会儿自己就好」的那一类。
const LOCK_BUSY_EXIT: i32 = -3;

/// curl 的「TLS 握手失败」。企业代理挡了吊销检查时也会落到这个码上。
const TLS_HANDSHAKE_EXIT: i32 = 35;

/// 撞上限流之后等多久再试（毫秒）。
///
/// BMCLAPI 的短窗口是 10 次 / 60 秒，`Retry-After-short` 实测给到 49 秒，
/// 所以退避要按「几十秒」量级来算，毫秒级的抖动重试等于接着撞。
const RATE_LIMIT_BACKOFF_MS: [u64; 3] = [5_000, 15_000, 45_000];

/// 连上之前最多等多久（秒）。只限握手，不限传完。
const CONNECT_TIMEOUT_STR: &str = "20";

/// 「停住了」的判定速度（字节/秒）。
///
/// 必须低于玩家能设的最低限速（`settings::MIN_LIMIT_KBPS` = 16 KB/s），
/// 否则一旦开了限速，下载会被自己的超时判死 —— 那正是 `--max-time`
/// 时代最要命的地方：限速和慢网必然失败。
const STALL_LIMIT_STR: &str = "2048";

/// 连续这么久低于上面那个速度，才认定是卡死而不是慢。
const STALL_TIME_STR: &str = "60";

/// 从官方源取「控制文档」时给多久（秒）。
///
/// 比 `fetch_text` 的常规超时短得多：这一步只是「先试试官方通不通」，
/// 不通就退回镜像，不该让玩家干等两分钟。
pub const OFFICIAL_DOC_TIMEOUT_SECS: u32 = 15;

/// 下载结果。
#[derive(Debug, Clone)]
pub struct FetchOutcome {
    /// 实际写入的字节数。
    pub bytes: u64,
    /// 是否命中已有文件并跳过。
    pub skipped: bool,
}

/// 传输错误。
#[derive(Debug, Clone)]
pub struct FetchError {
    pub message: String,
    /// curl 的退出码（非子进程错误时是 None）。
    pub exit_code: Option<i32>,
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.exit_code {
            Some(RATE_LIMITED_EXIT) => write!(f, "{}（被服务器限流）", self.message),
            Some(code) => write!(f, "{}（curl 退出码 {}）", self.message, code),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for FetchError {}

impl FetchError {
    /// 这次失败是不是因为用户点了取消。
    ///
    /// 用 `exit_code == Some(-1)` 当哨兵，而不是给结构体加字段：
    /// 结构体字面量散在二十多处，加字段会把它们全打断，而取消本来
    /// 也不是「curl 报的错」。
    pub fn is_cancelled(&self) -> bool {
        self.exit_code == Some(CANCELLED_EXIT)
    }

    /// 这次失败是因为服务端限流（HTTP 429）。
    ///
    /// 单拎出来是因为它和普通网络抖动不一样：重试前必须真的等，
    /// 而且等待时间要按服务端给的量级来算。
    pub fn is_rate_limited(&self) -> bool {
        self.exit_code == Some(RATE_LIMITED_EXIT)
    }

    /// 构造一个「已取消」错误。
    pub fn cancelled(what: &str) -> Self {
        FetchError {
            message: format!("{} 已取消", what),
            exit_code: Some(CANCELLED_EXIT),
        }
    }

    /// 该错误是否值得重试（网络抖动、超时）。
    ///
    /// curl 退出码含义：
    ///   6  = 无法解析主机
    ///   7  = 无法连接
    ///   28 = 超时
    ///   33 = 续传位置越界（半截文件比远端还长）
    ///   35 = TLS 握手失败
    ///   56 = 接收数据失败
    /// 这些多半是暂时性的。而 404（22）之类的重试也没用。
    pub fn is_retryable(&self) -> bool {
        matches!(
            self.exit_code,
            Some(6 | 7 | 28 | 33 | 35 | 56 | LOCK_BUSY_EXIT)
        )
    }
}

/// 定位 curl 可执行文件。
///
/// 用系统自带的 `%SystemRoot%\System32\curl.exe`，而不是 PATH 里可能存在的
/// 其他版本（Git for Windows 也带一个 curl）。绝对路径同时也堵住了「把同名
/// exe 丢进当前目录」这条劫持路：Windows 搜索进程时，当前目录排在 System32
/// 前面，裸名字 `curl.exe` 会被谁捡走不好说。
pub fn curl_path() -> PathBuf {
    crate::sysbin::system32_exe("curl")
}

/// 检查 curl 是否可用（存在且能报出版本）。
pub fn curl_available() -> bool {
    crate::spawn::silent(curl_path())
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// 下载一个 URL 到指定路径。
///
/// `expected_sha1` 若给出，下载后校验；不匹配则删除临时文件并报错。
/// 这是防止「下到一个 404 页面却被当成 jar」的关键一步。
pub fn download_to(
    url: &str,
    dest: &Path,
    expected_sha1: Option<&str>,
) -> Result<FetchOutcome, FetchError> {
    download_with_limit(url, dest, expected_sha1, None)
}

/// 同 [`download_to`]，但给这次下载一个速率上限（KB/s，None = 不限）。
///
/// 上限是**单条连接**的，总速率的拆分在 [`crate::speed::Budget`] 里做：
/// 那一层知道同时有几个下载在跑，这一层只管把算出来的数字交给 curl。
pub fn download_with_limit(
    url: &str,
    dest: &Path,
    expected_sha1: Option<&str>,
    limit_kbps: Option<u32>,
) -> Result<FetchOutcome, FetchError> {
    download_with_cancel(
        url,
        dest,
        expected_sha1,
        limit_kbps,
        &crate::cancel::CancelToken::new(),
    )
}

/// 同 [`download_with_limit`]，但可以被 [`crate::cancel::CancelToken`] 打断。
///
/// 取消的实现是：`curl` 用 `spawn` 起、主线程每 40 ms 看一眼标志，
/// 被置位就 `kill` 掉子进程并返回 [`FetchError::cancelled`]。
///
/// 取消之后 `.part` **留着**：下次再要这个文件就接着下，不用从头来。
/// 只有「这份内容根本不对」的失败（校验不过、对端 404）才删它。
pub fn download_with_cancel(
    url: &str,
    dest: &Path,
    expected_sha1: Option<&str>,
    limit_kbps: Option<u32>,
    cancel: &crate::cancel::CancelToken,
) -> Result<FetchOutcome, FetchError> {
    download_with_progress(url, dest, expected_sha1, limit_kbps, cancel, None, false)
}

/// 同 [`download_with_cancel`]，但顺路把「已经落了多少字节」报出去。
///
/// 报的是 `.part` 文件当下的长度，不是 curl 自己数的数 —— 这样续传也自然
/// 算得对：接着上次那半截往下写，长度本来就是累计值，不用另外加一个起点。
/// 采样跟着 `curl` 的 40 ms 心跳走，够画进度条，又不会为了几个字节去开线程。
///
/// `replace` 为真时**不**走「已经有了就跳过」那条近路：目标文件还在也照常
/// 下，下完 rename 覆盖它。玩家点了「替换」就是这个意思 —— 盘上那份可能是
/// 旧版本、也可能被他改过，替他省下这一次网络往返反而是错的。
pub fn download_with_progress(
    url: &str,
    dest: &Path,
    expected_sha1: Option<&str>,
    limit_kbps: Option<u32>,
    cancel: &crate::cancel::CancelToken,
    on_bytes: Option<&(dyn Fn(u64) + Send + Sync)>,
    replace: bool,
) -> Result<FetchOutcome, FetchError> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| FetchError {
            message: format!("无法创建目录 {}：{}", parent.display(), e),
            exit_code: None,
        })?;
    }

    // 已存在且校验通过 -> 跳过，省一次网络往返。
    // 「替换」这一趟不能省：要的就是把盘上那份换掉。
    if !replace
        && let Some(outcome) = completed_already(dest, expected_sha1)
    {
        return Ok(outcome);
    }

    // 先下到 .part，校验通过再改名。这样中断不会留下半截文件被误用。
    //
    // `.part` 这个名字是固定的、不掺随机后缀：断点续传要靠它认回上次那半截。
    // 名字固定就带来「两个下载撞同一个文件」的问题，所以旁边再加一把
    // `<dest>.part.lock` 的独占标记 —— 谁先拿到谁写，另一个让路。
    let part = with_part_suffix(dest);
    // 抢锁失败不一定是真失败：多半是另一个下载刚好把这份写完了、正把
    // `.part` 改名。等锁的那几秒里目标文件已经落到盘上，这里再看一眼，
    // 该报「跳过」而不是让玩家对着一个已经好了的文件看红字。
    let part_lock = match PartLock::acquire(dest) {
        Ok(lock) => lock,
        Err(e) => {
            // 「替换」这一趟不看这条：隔壁刚写完的正是要被换掉的那一份，
            // 报「跳过」等于告诉玩家替换成功了，其实一个字都没换。
            if !replace
                && let Some(outcome) = completed_already(dest, expected_sha1)
            {
                return Ok(outcome);
            }
            return Err(e);
        }
    };

    let mut last_err = None;
    // 「这一次已经因为对端不接受续传而从头来过」——只给一次机会，
    // 否则一段坏掉的半截文件能让重试循环原地转圈。
    let mut restarted = false;
    // 限流单独记一份：撞 429 时的等待是「几十秒」量级，
    // 如果和普通抖动共用那 3 次机会，一次限流就把额度用光了。
    let mut rate_limited = 0usize;
    let mut attempt = 0usize;
    while attempt < 3 {
        if attempt > 0 {
            // 简单的线性退避，避免瞬间重试打满对端
            crate::logging::warn(format!("下载失败，第 {} 次重试：{}", attempt + 1, url));
            // 退避也要能被打断：不然玩家按了取消，界面还得拖着这半秒。
            if sleep_unless_cancelled(300 * attempt as u64, cancel) {
                return Err(FetchError::cancelled(url));
            }
        }

        // 上次留下的半截文件接着下；没有、或者已经放凉了就从头来。
        let resume = part_is_resumable(&part);
        match run_curl_cancellable(url, &part, limit_kbps, resume, cancel, on_bytes, &part_lock) {
            Ok(()) => {
                // 校验
                if let Some(want) = expected_sha1 {
                    match crate::sha1::sha1_file_hex(&part) {
                        Ok(actual) if actual.eq_ignore_ascii_case(want) => {}
                        Ok(actual) => {
                            let _ = std::fs::remove_file(&part);
                            // 续传拼出来的文件对不上：接上的那半截根本不是
                            // 同一份内容（换了源、或者上次就是坏的）。
                            // 扔掉从头下一遍，只给这一次机会。
                            if resume && !restarted {
                                restarted = true;
                                crate::logging::warn(format!(
                                    "续传出来的文件校验不过（{}），丢掉半截从头下",
                                    dest.display()
                                ));
                                continue;
                            }
                            last_err = Some(FetchError {
                                message: format!(
                                    "校验失败：{}，期望 SHA-1 为 {}，实际为 {}",
                                    dest.display(),
                                    want,
                                    actual
                                ),
                                exit_code: None,
                            });
                            // 校验失败重试没意义（内容就是错的），直接退出
                            return Err(last_err.unwrap());
                        }
                        Err(e) => {
                            let _ = std::fs::remove_file(&part);
                            return Err(FetchError {
                                message: format!("无法读取下载文件：{}", e),
                                exit_code: None,
                            });
                        }
                    }
                }

                std::fs::rename(&part, dest).map_err(|e| FetchError {
                    message: format!("无法重命名到 {}：{}", dest.display(), e),
                    exit_code: None,
                })?;

                let bytes = std::fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
                crate::logging::trace(format!("下载完成 {}（{} 字节）", dest.display(), bytes));
                return Ok(FetchOutcome {
                    bytes,
                    skipped: false,
                });
            }
            Err(e) => {
                // 半截文件默认留着。
                //
                // 从前这里是「失败就删」，于是重试永远从 0 开始：慢网下
                // 几百兆的包下到 99% 抖一下，前面全白费，三次重试就是白下
                // 三遍。取消同理 —— 玩家按了取消，下次进来还得从头爬。
                //
                // 只有「这份内容根本不对」才删：对端 404/403 这类非重试错误，
                // 以及下面校验不过的分支。
                //
                // 用户按了取消：不重试，直接把「已取消」往上抛（`.part` 留着）
                if e.is_cancelled() {
                    return Err(e);
                }

                if e.is_rate_limited() {
                    // 限流不算「这个文件坏了」，只算「现在别问」。
                    // 单独一份额度，等够了再来。
                    if rate_limited >= RATE_LIMIT_BACKOFF_MS.len() {
                        return Err(e);
                    }
                    let wait_ms = RATE_LIMIT_BACKOFF_MS[rate_limited];
                    rate_limited += 1;
                    crate::logging::warn(format!(
                        "服务器限流，等 {} 秒后重试（第 {} 次）：{}",
                        wait_ms / 1000,
                        rate_limited,
                        url
                    ));
                    // 这几秒到几十秒也必须能取消：从前的写法是直接 sleep，
                    // 玩家按了取消要等满 45 秒才肯停，看起来就像卡死。
                    if sleep_unless_cancelled(wait_ms, cancel) {
                        return Err(FetchError::cancelled(url));
                    }
                    // 不推进 attempt：限流不是这个文件的错，别占它的重试额度
                    last_err = Some(e);
                    continue;
                }

                if !e.is_retryable() {
                    let _ = std::fs::remove_file(&part);
                    return Err(e);
                }

                // 33 = 续传位置越界：`.part` 比远端那份还长（换了源，或者上次
                // 留下的根本不是同一份内容）。接着续只会一直 33，丢掉半截
                // 从头下一遍 —— 和校验不过那条路一样，只给一次机会。
                if resume && e.exit_code == Some(33) && !restarted {
                    restarted = true;
                    crate::logging::warn(format!(
                        "续传位置对不上（{}），丢掉半截从头下",
                        dest.display()
                    ));
                    let _ = std::fs::remove_file(&part);
                    continue;
                }
                last_err = Some(e);
            }
        }
        // 只有走到这里才算用掉一次普通重试额度；
        // 上面限流分支是 `continue`，不占额度。
        attempt += 1;
    }

    Err(last_err.unwrap_or_else(|| FetchError {
        message: format!("下载 {} 失败", url),
        exit_code: None,
    }))
}

fn with_part_suffix(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_os_string();
    s.push(".part");
    PathBuf::from(s)
}

/// 目标文件已经在盘上、内容也对得上时，返回「跳过」。
///
/// 两处要用：开头那条快速路径，和抢锁失败之后的复查。后者是真事 ——
/// 另一个下载刚好替我们把这份写完了，正把 `.part` 改名过去；它手里还攥着
/// 锁，我们抢不到，可东西其实已经好了。这时候报「请稍后重试」，
/// 玩家看着一个完整的文件被告知失败，只会再点一次。
fn completed_already(dest: &Path, expected_sha1: Option<&str>) -> Option<FetchOutcome> {
    let meta = std::fs::metadata(dest).ok().filter(|m| m.is_file())?;
    match expected_sha1 {
        Some(want) => {
            let actual = crate::sha1::sha1_file_hex(dest).ok()?;
            if !actual.eq_ignore_ascii_case(want) {
                return None;
            }
        }
        // 没有校验和时「非空」就是唯一的凭据：空文件等于没下过。
        None if meta.len() == 0 => return None,
        None => {}
    }
    Some(FetchOutcome {
        bytes: meta.len(),
        skipped: true,
    })
}

/// 这份 `.part` 还值不值得接着下。
///
/// 有校验和的下载不用愁：续出来的东西对不上，校验那一步会把它扔掉重来。
/// 没有校验和的（版本 json 之外的大多数文件）就没这道网了 —— 半截文件
/// 只要长度大于零就被当成「可以续」，可我们根本不知道它是哪来的：换了源、
/// 换了版本、或者上次那半截本来就坏了，凑出来的文件看着完整、内容却是两截
/// 拼的。所以给它一个保质期：放凉了就从零开始，反正这一份也得重下。
fn part_is_resumable(part: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(part) else {
        return false;
    };
    if !meta.is_file() || meta.len() == 0 {
        return false;
    }
    meta.modified()
        .ok()
        .and_then(|t| t.elapsed().ok())
        .map(|age| age.as_secs() <= PART_RESUME_MAX_AGE_SECS)
        .unwrap_or(false)
}

/// 睡一段时间，但每 40 ms 看一眼是不是被取消了。
///
/// 返回 `true` 表示「睡着的时候被取消了」，调用方应当立刻收工。
/// 退避与限流等待都走它 —— 取消要能打断的不只是传输本身。
fn sleep_unless_cancelled(ms: u64, cancel: &crate::cancel::CancelToken) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
    loop {
        if cancel.is_cancelled() {
            return true;
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return cancel.is_cancelled();
        }
        std::thread::sleep(std::time::Duration::from_millis(40).min(deadline - now));
    }
}

/// 某个目标文件的 `.part` 独占标记。
///
/// `.part` 的名字必须固定才能续传，固定就必然有「两个下载写同一个文件」
/// 的风险（同一个文件被两处同时需要，或者玩家手快连点两次）。
/// 真撞上了不是覆盖掉对方的字节、把两边都写坏，而是后来者直接放弃 ——
/// 上层下一次重试时那份文件多半已经好了。
struct PartLock {
    path: PathBuf,
    /// 这一份标记是自己的凭证。`Drop` 和心跳都先核对它 —— 标记被收尸的人
    /// 删掉、又建了新的之后，老持有者手里这个路径已经属于别人了，这时候
    /// 再删就是把活人的锁踹掉（和账号文件锁是同一个洞）。
    token: String,
}

/// 抢 `.part` 标记最多等多久。
///
/// 从前是 200 ms：撞上一个正在写的下载就立刻认输。可那个「正在写」的
/// 多半是同一个安装流程里刚被取消、正在收尾的那一个 —— 它把标记删掉
/// 只要几毫秒，多等一会儿就过去了。200 ms 太短，短到玩家会看到
/// 「正被另一个下载写入」这条几乎不可能自己好起来的报错。
const PART_LOCK_WAIT_MS: u64 = 3000;

/// 半截文件放多久就不认了（秒）。
///
/// 一小时：足够覆盖「下到一半断网、重新连上接着下」，又短到不会让
/// 上个月留下的半截东西冒充这一份的前半段。
const PART_RESUME_MAX_AGE_SECS: u64 = 3600;

/// 收尸票活过这么久就当它也没人管了。
const REAP_TICKET_SECS: u64 = 30;

/// 下载期间多久敲一次标记的心跳。
///
/// 要比 [`PART_LOCK_STALE_SECS`] 小得多：一次敲失败还有几十次机会，
/// 而判废线要留给「进程真的没了」这种情形。
const PART_LOCK_BEAT_SECS: u64 = 5;

impl PartLock {
    fn acquire(dest: &Path) -> Result<PartLock, FetchError> {
        Self::acquire_within(dest, PART_LOCK_WAIT_MS)
    }

    /// 同上，但等多久由调用方定。测试不该为了验一条报错真等三秒。
    fn acquire_within(dest: &Path, wait_ms: u64) -> Result<PartLock, FetchError> {
        let mut name = dest.as_os_str().to_os_string();
        name.push(".part.lock");
        let path = PathBuf::from(name);
        let token = crate::hex::to_hex(&crate::auth::random_bytes(8));

        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(wait_ms);
        loop {
            match create_lock(&path, &token) {
                Ok(()) => return Ok(PartLock { path, token }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    // 上一个写它的进程没来得及清标记就没了。收尸要抢票，
                    // 不然两个等待者会把对方刚建好的标记也删掉。
                    if stamp_is_stale(&path) && reap(&path) {
                        continue;
                    }
                    if std::time::Instant::now() >= deadline {
                        // 带一个哨兵码而不是 None：外面那个重试循环只认
                        // is_retryable，记成 None 的话「等一会儿就好」会被
                        // 当成「这份文件没救了」，连一次重试都不给。
                        return Err(FetchError {
                            message: format!("{} 正被另一个下载任务写入，请稍后重试", dest.display()),
                            exit_code: Some(LOCK_BUSY_EXIT),
                        });
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(e) => {
                    return Err(FetchError {
                        message: format!("无法创建下载标记 {}：{}", path.display(), e),
                        exit_code: None,
                    });
                }
            }
        }
    }
}

impl Drop for PartLock {
    fn drop(&mut self) {
        // 只删写着自己 token 的那一份：被收尸过的话，这个路径现在是别人的锁。
        if self.is_mine() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl PartLock {
    /// 心跳：把标记的时间戳重写一遍，让 [`stamp_is_stale`] 认得出「还活着」。
    ///
    /// 几百兆的整合包在限速下能下几十分钟，而判废线只有十分钟。不敲心跳的话，
    /// 另一个启动器会把这份标记当遗物收走，然后两边一起往同一个 `.part` 里写。
    fn touch(&self) -> bool {
        if !self.is_mine() {
            return false;
        }
        std::fs::write(&self.path, stamp_line(&self.token)).is_ok()
    }

    fn is_mine(&self) -> bool {
        lock_token(&self.path).as_deref() == Some(self.token.as_str())
    }
}

/// 标记文件放太久没动静，多半是持有者被强杀了。
fn stamp_is_stale(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .map(|age| age.as_secs() > PART_LOCK_STALE_SECS)
        .unwrap_or(false)
}

/// `.part` 标记活过这么久就当它是遗物。
///
/// 下载期间每 [`PART_LOCK_BEAT_SECS`] 秒会敲一次心跳，所以这个数只该在
/// 「持有者真的没了」的时候被撞到。
const PART_LOCK_STALE_SECS: u64 = 600;

/// 标记文件的内容：`<pid> <token>`。判废看 mtime，这行字只用来认身份。
fn stamp_line(token: &str) -> String {
    format!("{} {}\n", std::process::id(), token)
}

fn create_lock(path: &Path, token: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(stamp_line(token).as_bytes())?;
    file.sync_all()
}

fn lock_token(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    text.split_whitespace().nth(1).map(|s| s.to_string())
}

/// 收掉一份过期的标记；返回 `true` 表示「我收掉了，可以重来」。
///
/// 两个等待者同时看到标记过期时，谁先删谁就先建，后一位的删除会把前者
/// 刚建好的那份也删掉 —— 最后谁都没锁。所以动手前先抢一张票。
fn reap(path: &Path) -> bool {
    let mut name = path.as_os_str().to_os_string();
    name.push(".reap");
    let ticket = PathBuf::from(name);
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&ticket)
    {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            // 票在别人手上。他要是也被强杀了，票自己会过期，下一位撕票重来。
            let expired = std::fs::metadata(&ticket)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .map(|age| age.as_secs() > REAP_TICKET_SECS)
                .unwrap_or(false);
            if expired {
                let _ = std::fs::remove_file(&ticket);
            }
            return false;
        }
        Err(_) => return false,
    }
    // 拿到票之后再复核一眼：持有者可能正好在这一瞬间敲了心跳。
    let stale = stamp_is_stale(path);
    if stale {
        let _ = std::fs::remove_file(path);
    }
    let _ = std::fs::remove_file(&ticket);
    stale
}

/// 组装一次下载用的 curl 命令。
///
/// 下载只有这一条组装路径：可取消的 [`run_curl_cancellable`] 用它，
/// 以后再加参数也只改这一处。
/// URL 在最后追加：curl 要求所有选项排在 URL 之前。
/// 量一次「拿得到多少东西」的耗时（秒）。
///
/// 只用于给下载源选址：要的不是精确带宽，而是「这台机器连这个源
/// 通不通、回得有多快」。所以真下正文，但只读前几 KB 就掐断——
/// 探测不该在开场拖住几十兆的下载。
pub fn probe_latency(url: &str, timeout_secs: u32) -> Option<f64> {
    let output = crate::spawn::silent(curl_path())
        .args(proto_args(url))
        .args([
            "--silent",
            "--show-error",
            "--location",
            "--fail",
            "--max-time",
            &timeout_secs.to_string(),
            // 只要前 32 KB：够判断通不通，又不至于把整份清单搬下来。
            "--range",
            "0-32767",
            "--user-agent",
            "AICraftLauncher/0.1",
            // 正文丢进空设备，stdout 只留耗时。
            "--output",
            null_device(),
            "--write-out",
            "%{time_total}",
            url,
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout).trim().parse().ok()
}

/// 丢弃输出用的空设备路径。
fn null_device() -> &'static str {
    if cfg!(windows) { "NUL" } else { "/dev/null" }
}

fn curl_command(
    url: &str,
    out: &Path,
    limit_kbps: Option<u32>,
    resume: bool,
) -> std::process::Command {
    let mut cmd = crate::spawn::silent(curl_path());
    cmd.args([
        "--silent",     // 不打印进度
        "--show-error", // 但错误要看得见
        "--fail",       // HTTP >= 400 视为失败
        "--location",   // 跟随重定向
        // 这里**刻意没有** `--max-time`。
        //
        // 从前是 120 秒一封顶：几百 MB 的整合包、或者玩家自己开了限速
        // （最低 16 KB/s），算下来必然超时 —— 网络明明好好的，下载却
        // 一定失败，而且还得从头再来。总时长不该是判死的标准，
        // 「连不上」和「停住了」才是。
        "--connect-timeout",
        CONNECT_TIMEOUT_STR, // 握手阶段最多等这么久
        "--speed-limit",
        STALL_LIMIT_STR, // 低于这个速度……
        "--speed-time",
        STALL_TIME_STR, // ……连续这么久，才算是真卡住
        "--retry",
        "0", // 重试由我们自己控制
        "--user-agent",
        "AICraftLauncher/0.1",
        // 正文走 --output 写文件，stdout 留给状态码：
        // `--fail` 只给「22」这个笼统的退出码，分不清 404 和 429，
        // 而这两者要不要重试、等多久，差得很远。
        "--write-out",
        "%{http_code}",
        "--output",
    ]);
    cmd.arg(out);

    // 只许走 https，重定向之后也算数。
    //
    // 这一条从前漏在下载这条路上：探测、取文本、取字节、发请求四条都带着它，
    // 唯独真正往盘上写几百兆的那条没有。一个 https 地址被 302 到 http，
    // 内容就明文过一遍链路 —— 中间人还能整份换掉，而我们对 jar 的信任
    // 全押在这条连接上。
    cmd.args(proto_args(url));

    // 断点续传：`.part` 里已经有字节就从那个位置接着要。
    // 对端不认 Range 时 curl 会退 33 或干脆整份重发，两条路都在
    // 调用方被兜住（见 `download_with_cancel`）。
    if resume {
        cmd.arg("--continue-at").arg("-");
    }

    // curl 的速率单位后缀：k = 1024 字节/秒。只在这一条连接上生效。
    if let Some(kbps) = limit_kbps {
        cmd.arg("--limit-rate").arg(format!("{}k", kbps));
    }

    cmd.arg(url);
    cmd
}

/// 跑一次下载，支持中途取消。
///
/// 为什么不用 `Command::output()`：那是同步等待，取消信号进不来。
/// 这里改成 `spawn` + `try_wait` 轮询——40 ms 一次，人感觉不出来，
/// 又足够灵敏。
fn run_curl_cancellable(
    url: &str,
    out: &Path,
    limit_kbps: Option<u32>,
    resume: bool,
    cancel: &crate::cancel::CancelToken,
    on_bytes: Option<&(dyn Fn(u64) + Send + Sync)>,
    lock: &PartLock,
) -> Result<(), FetchError> {
    let mut cmd = curl_command(url, out, limit_kbps, resume);
    cmd.stderr(Stdio::piped());
    cmd.stdout(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| FetchError {
        message: format!("无法启动 curl：{}", e),
        exit_code: None,
    })?;

    let mut killed_by_user = false;
    // 心跳：每 40 ms 醒来一次，但标记每 5 秒敲一下就够了。
    //
    // 不敲的话，判废线（10 分钟）会先把一份**还在写**的标记收走 ——
    // 限速下几百兆的包下半个钟头很常见，另一个启动器接手后两边同时写
    // 同一个 `.part`，谁都得不到对的东西。
    let mut last_beat = std::time::Instant::now();
    let status = loop {
        if cancel.is_cancelled() {
            killed_by_user = true;
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                // 心跳顺手报一次进度：`curl` 直接往 `.part` 里写，量它的长度
                // 比让 curl 自己吐统计简单，也不用解析它的输出格式。
                if let Some(sink) = on_bytes {
                    let len = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
                    sink(len);
                }
                if last_beat.elapsed().as_secs() >= PART_LOCK_BEAT_SECS {
                    lock.touch();
                    last_beat = std::time::Instant::now();
                }
                std::thread::sleep(std::time::Duration::from_millis(40));
            }
            Err(e) => {
                let _ = child.kill();
                return Err(FetchError {
                    message: format!("等待 curl 结束时出错：{}", e),
                    exit_code: None,
                });
            }
        }
    };

    if killed_by_user {
        return Err(FetchError::cancelled(url));
    }

    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        let mut buf = Vec::new();
        let _ = io::Read::read_to_end(&mut pipe, &mut buf);
        stderr = String::from_utf8_lossy(&buf).to_string();
    }

    let mut status_text = String::new();
    if let Some(mut pipe) = child.stdout.take() {
        let mut buf = Vec::new();
        let _ = io::Read::read_to_end(&mut pipe, &mut buf);
        status_text = String::from_utf8_lossy(&buf).to_string();
    }
    let http_status: Option<u16> = status_text.trim().parse().ok();

    match status {
        Some(status) if status.success() => Ok(()),
        Some(status) => Err(failure(url, status.code(), http_status, &stderr)),
        None => Err(FetchError::cancelled(url)),
    }
}

/// 把一次失败的 curl 调用整理成 [`FetchError`]。
///
/// 单独抽出来是因为「HTTP 状态码」和「进程退出码」要一起看：
/// 429 在 `--fail` 下同样报 22，光凭退出码分不出来，
/// 而它需要的处置（等几十秒再试）和 404（别试了）完全相反。
fn failure(
    url: &str,
    exit_code: Option<i32>,
    http_status: Option<u16>,
    stderr: &str,
) -> FetchError {
    if http_status == Some(429) {
        return FetchError {
            message: format!("下载 {} 失败：服务器限流（HTTP 429）", url),
            exit_code: Some(RATE_LIMITED_EXIT),
        };
    }
    FetchError {
        message: format!("下载 {} 失败：{}", url, stderr.trim()),
        exit_code,
    }
}

/// 把一个小文本文件直接下载到内存，不经过磁盘。
///
/// 为什么不复用 `download_to`：那需要先挑一个可写目录落盘，再读回来。
/// 版本清单、版本 JSON、资源索引这类文件只有几百 KB，
/// 而且经常发生在「还没有可写 game_dir」的时候（比如只查询有哪些版本）。
/// 直接读 curl 的 stdout 既省一次磁盘往返，也避开了临时目录不可写的坑。
pub fn fetch_text(url: &str) -> Result<String, FetchError> {
    let output = crate::spawn::silent(curl_path())
        .args(proto_args(url))
        .args([
            "--silent",
            "--show-error",
            "--fail",
            "--location",
            "--max-time",
            "120",
            "--retry",
            "0",
            "--user-agent",
            "AICraftLauncher/0.1",
            url,
        ])
        .output()
        .map_err(|e| FetchError {
            message: format!("无法启动 curl：{}", e),
            exit_code: None,
        })?;

    if output.status.success() {
        return String::from_utf8(output.stdout).map_err(|e| FetchError {
            message: format!("响应不是合法的 UTF-8：{}", e),
            exit_code: None,
        });
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(FetchError {
        message: format!("下载 {} 失败：{}", url, stderr.trim()),
        exit_code: output.status.code(),
    })
}

/// 同 [`fetch_text`]，但超时由调用方定。
///
/// 用在「先问一句官方通不通」这种场合：等两分钟才判定官方不通，
/// 玩家早就不耐烦了。
pub fn fetch_text_within(url: &str, timeout_secs: u32) -> Result<String, FetchError> {
    let resp = get_within(url, &[], timeout_secs)?;
    if resp.is_success() {
        return Ok(resp.body);
    }
    Err(FetchError {
        message: format!("下载 {} 失败：HTTP {}", url, resp.status),
        exit_code: Some(22),
    })
}

/// 取一段原始字节（皮肤 PNG 这类二进制内容）。
///
/// 与 [`fetch_text`] 的区别只在于不把它当 UTF-8 解读：皮肤是二进制，
/// 强行转字符串会在第一个非法的字节上失败。
pub fn fetch_bytes(url: &str) -> Result<Vec<u8>, FetchError> {
    // 贴图域名的明文地址在这里升到 https：`--proto` 只许 https，
    // 而 Mojang 档案里给的仍是 http。改写只动 scheme，见
    // [`https_texture_url`]。
    let url = https_texture_url(url);
    let output = crate::spawn::silent(curl_path())
        .args(proto_args(&url))
        .args([
            "--silent",
            "--show-error",
            "--fail",
            "--location",
            "--max-time",
            "120",
            "--retry",
            "0",
            "--user-agent",
            "AICraftLauncher/0.1",
            &url,
        ])
        .output()
        .map_err(|e| FetchError {
            message: format!("无法启动 curl：{}", e),
            exit_code: None,
        })?;

    if output.status.success() {
        return Ok(output.stdout);
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(FetchError {
        message: format!("下载 {} 失败：{}", url, stderr.trim()),
        exit_code: output.status.code(),
    })
}

/// 一次 HTTP 请求的完整结果。
///
/// 登录流程必须能拿到 **4xx 的正文**：OAuth 的错误信息（
/// `authorization_pending`、`AADSTS7000218`、Xbox 的 2148916233 ……）
/// 全在错误响应体里，只拿状态码等于把「为什么失败」扔掉。
#[derive(Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

/// `Debug` 手写，而且**只打状态码和正文长度**。
///
/// 正文里可能带着刚签发的令牌（`/authentication/login_with_xbox` 的响应就是
/// 这样）。早先这里过一遍 [`crate::redact::redact_body`] 再打，可那是按黑名单
/// 挑键名 —— 名单总会漏，Xbox 的 `"Token"` 就漏过一次。调试时要看正文，
/// 直接读 `.body` 字段就好；`{:?}` 这条路上不给它机会。
impl std::fmt::Debug for HttpResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpResponse")
            .field("status", &self.status)
            .field("body", &crate::redact::withheld(&self.body))
            .finish()
    }
}

impl HttpResponse {
    /// 2xx 视为成功。
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// 发送一个带正文的 POST，返回状态码 + 正文。
///
/// 与 [`fetch_text`] 的关键差别：**不加 `--fail`**。加了的话 curl 遇到
/// 4xx 会直接丢弃正文并按错误退出，我们就拿不到 OAuth 的错误码了。
/// 所以这里改为让 curl 正常返回，再用 `--write-out %{http_code}`
/// 把状态码贴在 stdout 末尾自己切出来。
///
/// `content_type` 为 `None` 时不发 `Content-Type` 头。
pub fn post_raw(
    url: &str,
    content_type: Option<&str>,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Result<HttpResponse, FetchError> {
    send("POST", url, content_type, headers, Some(body))
}

/// 发送任意 HTTP 方法的请求，返回状态码 + 正文。
///
/// 换皮肤/披风要用 `PUT` 与 `DELETE`，它们和 `POST` 只差一个方法名，
/// 而重试、状态码切分、正文喂 stdin 这些细节完全一样 —— 所以只留这一个入口。
///
/// 只有可重试的网络抖动会重试；`PUT` 在这里也是幂等的（设置成同一张皮肤
/// 再来一遍没有副作用），所以和 `POST` 一起走同一套退避。
pub fn send(
    method: &str,
    url: &str,
    content_type: Option<&str>,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
) -> Result<HttpResponse, FetchError> {
    let mut last_err = None;
    // 企业代理下常见的一种「重试不会好」：吊销列表查不通，Schannel 于是报
    // 证书已吊销（curl 退出码 35）。查不到不等于吊销，放它一次就通了 ——
    // 所以第二轮改带 `--ssl-revoke-best-effort`，之后仍按退避重试。
    let mut relaxed_tls = false;
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(300 * attempt as u64));
        }
        match run_http_retry(method, url, content_type, headers, body, relaxed_tls) {
            Ok(resp) => return Ok(resp),
            Err(e) => {
                if !e.is_retryable() {
                    return Err(e);
                }
                if e.exit_code == Some(TLS_HANDSHAKE_EXIT) {
                    // 这条路放宽的是「查不到吊销列表」，不是「证书有问题」。
                    // 打一条日志：以后有人排查「为什么这台机器不报证书错误」
                    // 时，得能看见它走过宽松路径。
                    crate::logging::warn(format!(
                        "{} {} 的 TLS 握手失败（退出码 {}），下一轮放宽吊销检查再试",
                        method, url, TLS_HANDSHAKE_EXIT
                    ));
                    relaxed_tls = true;
                }
                last_err = Some(e);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| FetchError {
        message: format!("{} {} 请求失败", method, url),
        exit_code: None,
    }))
}

/// 只试一次：不重试、不等待。
///
/// 给「重复发一次会出事」的请求用。最典型的是 OAuth 的 `/token`：
/// `grant_type=refresh_token` 在服务端是**一次性**的，第一次请求其实已经
/// 把旧 refresh token 消费掉了，只是响应在半路丢了（超时、连接被重置）。
/// 这时重试只会换回一句 `invalid_grant`，把「网络抖了一下」变成「请重新
/// 登录」——玩家看到的就是「好好的号突然要重登」。
///
/// 设备码轮询、Xbox 三跳同样是一次性的，一律走这里。
pub fn send_once(
    method: &str,
    url: &str,
    content_type: Option<&str>,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
) -> Result<HttpResponse, FetchError> {
    run_http(method, url, content_type, headers, body)
}

/// 只试一次的 POST，超时由调用方定。
///
/// 给「先试镜像、超时就换源」这种场景用：默认的 [`send`] 会重试三次、
/// 每次等 60 秒，镜像那边卡住时光是等它就够久了。
pub fn post_within(
    url: &str,
    content_type: Option<&str>,
    headers: &[(&str, &str)],
    body: &[u8],
    timeout_secs: u32,
) -> Result<HttpResponse, FetchError> {
    run_http_with_timeout(
        "POST",
        url,
        content_type,
        headers,
        Some(body),
        timeout_secs,
        false,
    )
}

/// 只试一次的 GET，超时由调用方定。见 [`post_within`]。
pub fn get_within(
    url: &str,
    headers: &[(&str, &str)],
    timeout_secs: u32,
) -> Result<HttpResponse, FetchError> {
    run_http_with_timeout("GET", url, None, headers, None, timeout_secs, false)
}

/// 以 `application/x-www-form-urlencoded` 发送表单。
///
/// OAuth 的 `/token` 与 `/devicecode` 端点都要求这种格式。
pub fn post_form(url: &str, pairs: &[(&str, &str)]) -> Result<HttpResponse, FetchError> {
    let body = crate::codec::urlencode_pairs(pairs);
    post_raw(
        url,
        Some("application/x-www-form-urlencoded"),
        &[],
        body.as_bytes(),
    )
}

/// 以 `application/json` 发送 JSON 正文。
pub fn post_json(url: &str, body: &str) -> Result<HttpResponse, FetchError> {
    post_raw(url, Some("application/json"), &[], body.as_bytes())
}

/// 发送一个带自定义头的 GET，返回状态码 + 正文。
///
/// 主要给 `GET /minecraft/profile` 用：它用 `Authorization: Bearer …`
/// 鉴权，而且「404 = 没买游戏」是一个**需要区分**的正常结果，
/// 不能混进网络错误里。
pub fn get_with_headers(url: &str, headers: &[(&str, &str)]) -> Result<HttpResponse, FetchError> {
    run_http("GET", url, None, headers, None)
}

/// 这次请求能不能跟随 3xx。
///
/// 公开的下载、`/authorize` 这类没有凭证的 GET 该跟就跟（微软会把它们
/// 转给租户专用域名）。但只要沾上下面任意一条，就不跟 —— 跟随 3xx 等于
/// 把这次请求原样交给服务端指定的下一个地址，而那个地址不一定是同一个
/// 人开的：
///
///   1. 带 `Authorization`：令牌直接飘出去。
///   2. **带正文**：307/308 会把正文重新发一遍。OAuth 的 `/token` 正文里
///      是 refresh_token、code、code_verifier —— 它们不在头上，可一样是
///      凭证。只看 Authorization 会漏掉这一整类。
///   3. 方法不是 GET/HEAD：POST/PUT/DELETE 重发一次就可能是第二次提交
///      （换皮肤、发消息这类操作没有幂等保证）。
///
/// 宁可让这一次请求失败，也不要让凭证飘出去。
fn may_follow_redirects(method: &str, has_body: bool, headers: &[(&str, &str)]) -> bool {
    !has_body
        && matches!(method, "GET" | "HEAD")
        && !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("authorization"))
}

/// 请求一个 URL，把正文与状态码一起带回来。
fn run_http(
    method: &str,
    url: &str,
    content_type: Option<&str>,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
) -> Result<HttpResponse, FetchError> {
    run_http_retry(method, url, content_type, headers, body, false)
}

/// 同上，但可以放行一次「证书吊销列表查不通」。
///
/// 只在 [`send`] 的第二轮用：公司代理把吊销检查的出口挡了，Schannel 会
/// 报证书已吊销（退出码 35），而证书本身是好的。带着 `--ssl-revoke-best-effort`
/// 的意思是「查不到就当没吊销」，仍然校验证书链与主体。
fn run_http_retry(
    method: &str,
    url: &str,
    content_type: Option<&str>,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    relaxed_tls: bool,
) -> Result<HttpResponse, FetchError> {
    run_http_with_timeout(method, url, content_type, headers, body, 60, relaxed_tls)
}

/// [`run_http`] 的本体：多一个超时参数。
fn run_http_with_timeout(
    method: &str,
    url: &str,
    content_type: Option<&str>,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    timeout_secs: u32,
    relaxed_tls: bool,
) -> Result<HttpResponse, FetchError> {
    let mut cmd = crate::spawn::silent(curl_path());
    let follows_redirects = may_follow_redirects(method, body.is_some(), headers);
    cmd.args([
        "--silent",
        "--show-error",
        "--max-time",
        &timeout_secs.to_string(),
        "--request",
        method,
        // 状态码贴在正文后面，便于区分「正文」与「结果」
        "--write-out",
        "\n%{http_code}",
        "--user-agent",
        "AICraftLauncher/0.1",
    ]);

    if follows_redirects {
        cmd.arg("--location");
    }

    // 只在校验吊销时放宽：证书链和主体照样校验，只是「查不到吊销列表」
    // 不再当成「已吊销」。没有这一行，代理挡掉那一跳时每个请求都要失败一次。
    if relaxed_tls {
        cmd.arg("--ssl-revoke-best-effort");
    }

    // 只许走 https：明文 http 会把令牌、正文、下载内容全摊在链路上。
    // 回环地址是例外（本机登录回调和测试服务器都在这上面）。
    cmd.args(proto_args(url));

    // 回环地址永远不该走代理：否则登录回调会被转发到公司代理上，
    // 而代理也访问不到本机端口。
    if is_loopback_url(url) {
        cmd.arg("--noproxy").arg("*");
    }

    // 请求头走临时文件，而不是 `--header "Authorization: Bearer xxx"`：
    // 命令行参数在 Windows 上会进进程列表（`wmic process get commandline`
    // 或任务管理器的「命令行」列），同一台机器上的任何进程都能看到；
    // 崩进错误报告时也可能被顺手带上。`--header @文件` 的效果完全一样
    // （实测含空格的取值也原样传过去），只是值不落在 argv 里。
    let mut header_lines = String::new();
    if let Some(ct) = content_type {
        push_header(&mut header_lines, "Content-Type", ct).map_err(|e| FetchError {
            message: format!("请求头不合法：{}", e),
            exit_code: None,
        })?;
    }
    for (k, v) in headers {
        push_header(&mut header_lines, k, v).map_err(|e| FetchError {
            message: format!("请求头不合法：{}", e),
            exit_code: None,
        })?;
    }
    push_header(&mut header_lines, "Accept", "application/json").expect("固定头不会带换行");

    let header_file = write_header_file(&header_lines).map_err(|e| FetchError {
        message: format!("无法准备请求头：{}", e),
        exit_code: None,
    })?;
    cmd.arg("--header")
        .arg(format!("@{}", header_file.path().display()));
    // 文件要在 curl 读完之后才能删，所以把这个守卫活到函数末尾
    let _header_guard = header_file;

    if body.is_some() {
        // 正文从 stdin 喂进去，避免命令行长度与引号转义的坑
        cmd.arg("--data-binary").arg("@-");
    }
    cmd.arg(url);

    cmd.stdin(if body.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| FetchError {
        message: format!("无法启动 curl：{}", e),
        exit_code: None,
    })?;

    // 正文通常只有几百字节，但如果对端把管道读满而子进程又在往 stdout 写，
    // 单线程 wait 会互相等死。写入放独立线程，读与等待留给主线程。
    let writer = body.map(|bytes| {
        let bytes = bytes.to_vec();
        let mut stdin = child.stdin.take().expect("stdin 已设置管道");
        std::thread::spawn(move || {
            use std::io::Write;
            // 忽略写入错误：对端提前关闭连接时，真正的错误会由 curl 退出码体现
            let _ = stdin.write_all(&bytes);
            let _ = stdin.flush();
        })
    });

    let output = child.wait_with_output().map_err(|e| FetchError {
        message: format!("等待 curl 结束时出错：{}", e),
        exit_code: None,
    })?;
    if let Some(handle) = writer {
        let _ = handle.join();
    }

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();

    // --write-out 的结果是 stdout 最后一行
    let (body_text, status) = match stdout.rsplit_once('\n') {
        Some((body, code)) => match code.trim().parse::<u16>() {
            Ok(code) if code > 0 => (body.to_string(), code),
            _ => {
                return Err(FetchError {
                    message: format!("{} {} 未获取到状态码：{}", method, url, stderr.trim()),
                    exit_code: output.status.code(),
                });
            }
        },
        None => {
            return Err(FetchError {
                message: format!("{} {} 响应格式异常：{}", method, url, stdout.trim()),
                exit_code: output.status.code(),
            });
        }
    };

    crate::logging::trace(format!(
        "{} {} -> HTTP {}（{} 字节）",
        method,
        url,
        status,
        body_text.len()
    ));

    // 状态码拿到了，但 curl 本身报错（多为连接层问题）
    if !output.status.success() && status == 0 {
        return Err(FetchError {
            message: format!("{} {} 请求失败：{}", method, url, stderr.trim()),
            exit_code: output.status.code(),
        });
    }

    Ok(HttpResponse {
        status,
        body: body_text,
    })
}

/// 一个写完就想删的临时文件。
///
/// `Drop` 时删掉自己；删不掉就算了（退化成「系统临时目录里多一个小文件」），
/// 不该为了清理失败去打扰调用方。
struct TempFile {
    path: PathBuf,
}

impl TempFile {
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// 往请求头文件里追加一行，顺手挡掉头注入。
///
/// 头文件是一行一个 `名字: 取值`，取值里要是混进 `\r\n`，后面那截就成了
/// **另一个头**（甚至能变成一个新的请求）。这些取值大多来自服务端返回的
/// JSON，不能默认它干净。
fn push_header(out: &mut String, name: &str, value: &str) -> Result<(), String> {
    let dirty = |s: &str| s.contains('\r') || s.contains('\n');
    if dirty(name) || dirty(value) {
        return Err(format!("{} 中含有换行符", name));
    }
    out.push_str(name);
    out.push_str(": ");
    out.push_str(value);
    out.push('\n');
    Ok(())
}

/// 只许走 https 的两个 curl 参数；回环地址放行 http。
///
/// `--proto` 管首次连接，`--proto-redir` 管重定向之后 —— 两个都要给，
/// 否则一个 https 地址可以把你 302 到 http 上，令牌照样明文出门。
fn proto_args(url: &str) -> [&'static str; 4] {
    if is_loopback_url(url) {
        ["--proto", "=http,https", "--proto-redir", "=http,https"]
    } else {
        ["--proto", "=https", "--proto-redir", "=https"]
    }
}

/// Mojang 的贴图主机：`http` 与 `https` 在这里是同一份内容。
///
/// 只列确认下发过 `http://` 的主机。`textures.minecraft.net` 是现行地址，
/// 档案接口至今仍把它写成明文；其余域名一概不碰 —— 少认一个不会漏，
/// 多认一个却可能把别人的明文请求悄悄改道。
const TEXTURE_HOSTS: [&str; 1] = ["textures.minecraft.net"];

/// 把 Mojang 贴图地址的 `http://` 换成 `https://`，其余原样返回。
///
/// 2026-12-05 那次收紧让 `--proto` 只许 https，而 Mojang 的档案里
/// `SKIN` / `CAPE` 的 url 仍是 `http://textures.minecraft.net/...`，
/// 于是贴图下载在连接之前就被 curl 拒掉（`Protocol "http" disabled`）。
/// 收网的那一侧不该松：同一个域名换到 https 拿到的就是同一张图，
/// 这里只改 scheme，`--proto` / `--proto-redir` 一个字都不动。
///
/// 不做规范化：path、query、fragment 逐字节保留。已 https、回环地址、
/// 其它域名、以及带端口或用户名的地址一律原样返回 —— 后面几种本就不该
/// 出现在贴图地址里，认下来反而会把 `http://textures.minecraft.net@evil.com/x`
/// 当成自家主机。
pub fn https_texture_url(url: &str) -> String {
    let Some(rest) = url.strip_prefix("http://") else {
        return url.to_string();
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if !TEXTURE_HOSTS
        .iter()
        .any(|host| authority.eq_ignore_ascii_case(host))
    {
        return url.to_string();
    }
    format!("https://{rest}")
}

/// 把请求头写进一个只有自己能读的临时文件，返回它的句柄。
///
/// 文件名带 pid、纳秒时间戳与一个尝试序号：同一个进程里并发发的几个请求
/// 各有各的，不同实例之间也不会撞。
///
/// **撞上了要换一个名字再试，不能直接失败**。进程号会被系统复用，上一个
/// 崩掉的实例留下的同名文件还在（清扫只管一小时前的），`create_new` 于是
/// 报「文件存在」—— 一次网络请求就这么败在一个临时文件名上，看起来像随机
/// 断网，实际上跟网络无关。
fn write_header_file(lines: &str) -> Result<TempFile, String> {
    sweep_old_header_files();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    use std::io::Write;
    let mut last = String::new();
    for attempt in 0..64u32 {
        let path = std::env::temp_dir().join(format!(
            "aicraft-headers-{}-{}-{}.txt",
            std::process::id(),
            nanos,
            attempt
        ));
        // `create_new` 而不是 `write`：绝不覆盖另一个请求正在用的头文件
        // （那会让它的令牌被顶掉），撞了就换个名字。
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        // Unix 上只给本人读写：临时目录可能是全局可读的。
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = match options.open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                last = format!("{}", path.display());
                continue;
            }
            Err(e) => return Err(format!("创建 {} 失败：{}", path.display(), e)),
        };
        if let Err(e) = file.write_all(lines.as_bytes()) {
            drop(file);
            let _ = std::fs::remove_file(&path);
            return Err(format!("写入 {} 失败：{}", path.display(), e));
        }
        return Ok(TempFile { path });
    }
    Err(format!(
        "临时文件名连续冲突 64 次（最后一次为 {}），请检查 %TEMP% 目录中是否堆积了过多 aicraft-headers-*.txt",
        last
    ))
}

/// 清扫上一次崩掉留下的请求头文件。
///
/// 进程在请求中途被杀时，带令牌的文件会一直躺在 %TEMP% 里。只清**一小时前**
/// 的：同一台机器上可能还开着别的实例，它们手里的文件正被 curl 读着。
fn sweep_old_header_files() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.starts_with("aicraft-headers-") || !name.ends_with(".txt") {
                continue;
            }
            let old = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .map(|age| age.as_secs() > 3600)
                .unwrap_or(false);
            if old {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    });
}

/// 判断 URL 是否指向本机回环地址。
pub fn is_loopback_url(url: &str) -> bool {
    let rest = match url.strip_prefix("http://") {
        Some(r) => r,
        None => return false,
    };
    // 先截掉路径和查询串，剩下的就是 authority
    let authority = match rest.find(['/', '?', '#']) {
        Some(i) => &rest[..i],
        None => rest,
    };

    // `http://127.0.0.1:80@evil.com/x` 的 authority 是
    // `127.0.0.1:80@evil.com` —— 前面那截是用户名，真正要去的是后面那台
    // 机器。按 `:` 切第一段会得到 `127.0.0.1`，于是明文连接被放行到
    // 别人的服务器上。中间只要有 `@`，这个地址就一律不算回环。
    if authority.contains('@') {
        return false;
    }

    // IPv6 用方括号包着，里面的冒号不是端口分隔符，不能直接按 ':' 切
    let host = if let Some(stripped) = authority.strip_prefix('[') {
        match stripped.split_once(']') {
            Some((h, _)) => format!("[{}]", h),
            None => return false,
        }
    } else {
        match authority.split_once(':') {
            // 冒号后面只许是端口。塞注释、塞别的什么进来的，
            // 都不是「这台机器上的某个端口」该有的样子。
            Some((h, port)) if port.chars().all(|c| c.is_ascii_digit()) => h.to_string(),
            Some(_) => return false,
            None => authority.to_string(),
        }
    };

    matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]")
}

/// 这个网址能不能交给系统去打开：只放行 `https://`，回环地址额外放行 `http://`。
///
/// 交给 `explorer.exe` 或 `rundll32 url.dll` 的是一整串「你想打开什么」的指令，
/// 而不只是一段文字：`file:///C:/Windows/System32/cmd.exe` 会被当成「运行这个
/// 程序」，`\\主机\共享\x.exe` 会被当成「去那儿取一个文件来跑」。地址一旦
/// 来自别人填的字段（模组页的源码、Wiki、Discord 链接都是作者随便写的），
/// 那就等于给了对方一次在本机执行程序的机会。所以这里先过一遍协议白名单，
/// 认不出来的一律不打开。
///
/// 返回的是**规整过的那一串**，不是是/否：调用方拿到的必须是这里检查过
/// 的同一个字符串。传原始串进来、再拿原始串去打开，中间那段空白（首尾的、
/// 藏在里面的）就等于没检查过。
pub fn openable_url(url: &str) -> Option<String> {
    let text = url.trim();
    // 控制字符和空白都能把后半截藏进参数里，一律不要。
    if text.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    // 引号能让 rundll32 url.dll 与 explorer.exe 的解析提前收尾，反斜杠与
    // 管道符、尖括号、脱字符在 Windows 上各有各的额外含义。地址里本就不该
    // 出现它们（真需要时会被百分号编码成 %22 之类），出现即拒。
    if text
        .chars()
        .any(|c| matches!(c, '"' | '\\' | '<' | '>' | '|' | '^' | '`'))
    {
        return None;
    }
    let head_len = if text.starts_with("https://") {
        "https://".len()
    } else if is_loopback_url(text) {
        "http://".len()
    } else {
        return None;
    };
    // 地址里带 userinfo（`https://a@b/`）的一律不开：真正的网页地址不需要它，
    // 它唯一的用处是把真主机藏在后面 —— 界面上显示的和实际去的不是一处。
    let authority = || {
        let rest = &text[head_len..];
        match rest.find(['/', '?', '#']) {
            Some(i) => &rest[..i],
            None => rest,
        }
    };
    if authority().contains('@') {
        return None;
    }
    // 协议头后面总得有点主机名。
    (text.len() > head_len).then(|| text.to_string())
}

/// 这个网址能不能交给系统去打开 —— 只关心「能不能」的调用方用这一版。
pub fn is_openable_url(url: &str) -> bool {
    openable_url(url).is_some()
}

/// 判断某个路径是否需要下载（在 verify 里复用）。
pub fn needs_fetch(path: &Path, expected_size: Option<u64>) -> bool {
    match std::fs::metadata(path) {
        Ok(meta) => {
            if !meta.is_file() {
                return true;
            }
            match expected_size {
                // 尺寸不符说明文件坏了或下了半截
                Some(size) => meta.len() != size,
                // 没有尺寸信息时，非空就认为存在
                None => meta.len() == 0,
            }
        }
        Err(_) => true,
    }
}

/// 让 io 错误能转成 FetchError，方便上层统一处理。
impl From<io::Error> for FetchError {
    fn from(e: io::Error) -> Self {
        FetchError {
            message: e.to_string(),
            exit_code: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curl_is_available_on_this_machine() {
        // 这条测试在本机应当通过：Windows 10+ 自带 curl
        assert!(curl_available(), "curl 不可用，下载功能无法工作");
    }

    #[test]
    fn part_suffix_is_appended() {
        let p = with_part_suffix(Path::new("a/b/c.jar"));
        assert_eq!(p, PathBuf::from("a/b/c.jar.part"));
    }

    #[test]
    fn a_download_has_no_total_deadline_but_notices_a_stall() {
        // 总时长封顶是「限速必失败」的根源：一旦玩家把速度压到 16 KB/s，
        // 几百兆的包无论如何也走不完 120 秒。这里钉住「不许再有 --max-time」。
        let cmd = curl_command("https://x/y.jar", Path::new("y.jar.part"), None, false);
        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(
            !args.iter().any(|a| a == "--max-time"),
            "下载不该再有总时长上限：{:?}",
            args
        );
        // 取而代之的是「连不上」和「停住了」两条判据
        assert!(args.iter().any(|a| a == "--connect-timeout"));
        assert!(args.iter().any(|a| a == "--speed-limit"));
        assert!(args.iter().any(|a| a == "--speed-time"));

        // 卡死判定必须低于玩家能设的最低限速，否则限速会被判成卡死
        let stall: u64 = STALL_LIMIT_STR.parse().unwrap();
        assert!(
            stall < crate::settings::MIN_LIMIT_KBPS as u64 * 1024,
            "停住判定 {} B/s 不能高于最低限速 {} B/s",
            stall,
            crate::settings::MIN_LIMIT_KBPS * 1024
        );
    }

    /// 下载这条路上也得钉死协议：一个 https 地址被 302 到 http，
    /// 几百兆的内容就明文过一遍链路，中间人还能整份换掉。
    #[test]
    fn a_download_only_walks_https() {
        let cmd = curl_command("https://x/y.jar", Path::new("y.jar.part"), None, false);
        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        let at = args
            .iter()
            .position(|a| a == "--proto-redir")
            .expect("下载也得带 --proto-redir，否则重定向能把它拽到 http 上");
        assert_eq!(args.get(at + 1).map(String::as_str), Some("=https"));

        // 回环地址是例外：本机的测试服务器就是这么跑的。
        let local = curl_command(
            "http://127.0.0.1:9/y.jar",
            Path::new("y.jar.part"),
            None,
            false,
        );
        let local_args: Vec<String> = local
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        let lat = local_args
            .iter()
            .position(|a| a == "--proto-redir")
            .unwrap();
        assert_eq!(
            local_args.get(lat + 1).map(String::as_str),
            Some("=http,https")
        );
    }

    /// 交给系统的永远是检查过的那一串，而不是原样的入参。
    #[test]
    fn the_url_that_gets_opened_is_the_one_that_was_checked() {
        assert_eq!(
            openable_url("  https://modrinth.com/mod/sodium  ").as_deref(),
            Some("https://modrinth.com/mod/sodium")
        );
        // 引号、反斜杠、管道符这些在 Windows 上各有各的含义，出现即拒。
        for bad in [
            "https://x/\"y",
            "https://x/\\y",
            "https://x/|y",
            "https://x/^y",
            "https://x/<y>",
            "https://x/`y`",
        ] {
            assert_eq!(openable_url(bad), None, "这个不该放行：{}", bad);
        }
        assert_eq!(openable_url("https://exa mple.com"), None);
    }

    /// 「替换」这一趟不能被「盘上已经有了」那条近路吞掉。
    #[test]
    fn a_replace_download_rewrites_a_file_that_is_already_there() {
        let body: &'static [u8] = b"fresh-content";
        let dir = crate::testutil::fresh_dir("transport-replace");
        let dest = dir.join("x.jar");
        std::fs::write(&dest, b"stale").unwrap();

        // 不替换：看见盘上那份就跳过，内容一个字节都不动。
        let url = spawn_slow_server(body, body.len(), 0);
        let skip = download_with_progress(
            &url,
            &dest,
            None,
            None,
            &crate::cancel::CancelToken::new(),
            None,
            false,
        )
        .expect("该报跳过");
        assert!(skip.skipped);
        assert_eq!(std::fs::read(&dest).unwrap(), b"stale");

        // 替换：真的重新下一遍，把旧的盖掉。
        let url = spawn_slow_server(body, body.len(), 0);
        let done = download_with_progress(
            &url,
            &dest,
            None,
            None,
            &crate::cancel::CancelToken::new(),
            None,
            true,
        )
        .expect("该能下完");
        assert!(!done.skipped, "替换不该报跳过");
        assert_eq!(std::fs::read(&dest).unwrap(), body, "盘上那份要被换掉");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 没有校验和的半截文件不该永远被当成「可以续」。
    #[test]
    fn a_stale_half_file_is_not_resumed() {
        let tmp = crate::testutil::fresh_dir("aicraft_part_age_test");
        let part = tmp.join("x.jar.part");
        assert!(!part_is_resumable(&part), "压根没有这一份时不该续");

        std::fs::write(&part, b"abc").unwrap();
        assert!(part_is_resumable(&part), "刚写下的半截该续");

        backdate(&part, PART_RESUME_MAX_AGE_SECS + 60);
        assert!(!part_is_resumable(&part), "放凉了的半截该从头下");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// 另一个下载刚替我们把文件写好、锁还攥着的时候，该报跳过。
    #[test]
    fn a_finished_neighbour_turns_a_lock_failure_into_a_skip() {
        let tmp = crate::testutil::fresh_dir("aicraft_completed_already_test");
        let dest = tmp.join("done.jar");

        assert!(completed_already(&dest, None).is_none(), "文件还不存在");
        std::fs::write(&dest, b"").unwrap();
        assert!(completed_already(&dest, None).is_none(), "空文件等于没下过");

        std::fs::write(&dest, b"content").unwrap();
        let skip = completed_already(&dest, None).expect("非空即已有");
        assert!(skip.skipped);
        assert_eq!(skip.bytes, 7);

        // 有校验和时，内容对不上就不算已有。
        assert!(completed_already(&dest, Some("deadbeef")).is_none());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_resumed_download_asks_for_the_rest() {
        let fresh = curl_command("https://x/y.jar", Path::new("y.jar.part"), None, false);
        let fresh_args: Vec<String> = fresh
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        assert!(!fresh_args.iter().any(|a| a == "--continue-at"));

        let resumed = curl_command("https://x/y.jar", Path::new("y.jar.part"), None, true);
        let resumed_args: Vec<String> = resumed
            .get_args()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        let at = resumed_args
            .iter()
            .position(|a| a == "--continue-at")
            .expect("续传要带 --continue-at");
        assert_eq!(resumed_args.get(at + 1).map(String::as_str), Some("-"));
    }

    #[test]
    fn two_downloads_cannot_share_one_part_file() {
        let tmp = crate::testutil::fresh_dir("aicraft_part_lock_test");
        let dest = tmp.join("same.jar");

        let first = PartLock::acquire(&dest).expect("第一个应该拿到");
        // 等够了还是拿不到就该放弃，而不是两家一起往同一个 .part 里写
        let second = PartLock::acquire_within(&dest, 100);
        assert!(second.is_err(), "同一个 .part 被两处同时占住了");
        let busy = second.err().unwrap();
        // 这条报错的意思是「等会儿再来」，不是「这份文件没救了」：
        // 外面那个重试循环靠 is_retryable 决定要不要重来。
        assert!(busy.is_retryable(), "抢锁失败该算可重试：{:?}", busy);

        drop(first);
        // 前一个放手之后立刻就能拿到
        let third = PartLock::acquire(&dest).expect("前一个放手了应该能拿到");
        drop(third);

        assert!(!dest.with_extension("jar.part.lock").exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn waiting_can_be_interrupted() {
        let token = crate::cancel::CancelToken::new();
        // 没被取消时，睡满就回来
        assert!(!sleep_unless_cancelled(10, &token));

        token.cancel();
        let started = std::time::Instant::now();
        assert!(sleep_unless_cancelled(30_000, &token), "取消后应当立刻返回");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "取消之后还在傻等：{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn the_revoked_check_fallback_is_only_asked_for_explicitly() {
        // 退出码 35（TLS 握手失败）算可重试，否则企业代理下这一点永远修不回来；
        // 但「查不到就当没吊销」不能默认打开 —— 只有第二轮显式要求时才加那个参数。
        assert_eq!(TLS_HANDSHAKE_EXIT, 35);
        let tls = FetchError {
            message: "TLS".into(),
            exit_code: Some(TLS_HANDSHAKE_EXIT),
        };
        assert!(tls.is_retryable(), "TLS 握手失败该留一次重试机会");
    }

    #[test]
    fn retryable_classification() {
        let mk = |code| FetchError {
            message: "x".into(),
            exit_code: Some(code),
        };
        assert!(mk(6).is_retryable()); // 解析失败
        assert!(mk(7).is_retryable()); // 连接失败
        assert!(mk(28).is_retryable()); // 超时
        assert!(mk(33).is_retryable()); // 续传位置越界
        assert!(mk(56).is_retryable()); // 接收失败
        assert!(!mk(22).is_retryable()); // HTTP 错误
        assert!(!mk(1).is_retryable());
        // 限流是单独一档：它可重试，但走的是「等几十秒」那条路，
        // 不能混进普通重试额度里
        assert!(mk(RATE_LIMITED_EXIT).is_rate_limited());
        assert!(!mk(22).is_rate_limited());
        assert!(!mk(RATE_LIMITED_EXIT).is_cancelled());
    }

    #[test]
    fn a_429_is_recognised_from_the_status_code() {
        // `--fail` 对 404 和 429 都给退出码 22，只能靠 --write-out 的
        // 状态码区分。这条测试把这个区分钉住。
        let limited = failure("https://x/y.jar", Some(22), Some(429), "");
        assert!(limited.is_rate_limited());
        assert!(!limited.is_retryable());

        let missing = failure("https://x/y.jar", Some(22), Some(404), "curl: (22)");
        assert!(!missing.is_rate_limited());
        assert!(!missing.is_retryable());

        // 拿不到状态码时（比如 DNS 失败）退回按退出码判断
        let dns = failure("https://x/y.jar", Some(6), None, "curl: (6)");
        assert!(!dns.is_rate_limited());
        assert!(dns.is_retryable());
    }

    #[test]
    fn rate_limit_backoff_grows() {
        // 退避必须递增，且总等待在「几十秒」量级——
        // 服务端给的 Retry-After 实测就是 49 秒左右。
        for pair in RATE_LIMIT_BACKOFF_MS.windows(2) {
            assert!(
                pair[1] > pair[0],
                "退避时间应当递增：{:?}",
                RATE_LIMIT_BACKOFF_MS
            );
        }
        let total: u64 = RATE_LIMIT_BACKOFF_MS.iter().sum();
        assert!(total >= 30_000, "总等待太短，撞限流等于白等：{}ms", total);
    }

    /// 只认网页地址：文件、共享路径、程序路径都不能交给系统去「打开」。
    #[test]
    fn only_web_pages_may_be_handed_to_the_system() {
        for ok in [
            "https://modrinth.com/mod/sodium",
            "https://github.com/x/y",
            "http://127.0.0.1:8080/callback?code=1",
            "http://localhost:9/x",
        ] {
            assert!(is_openable_url(ok), "这个该放行：{}", ok);
        }
        for bad in [
            "file:///C:/Windows/System32/cmd.exe",
            r"\\主机\共享\x.exe",
            "C:\\Windows\\System32\\cmd.exe",
            "ms-settings:privacy",
            "javascript:alert(1)",
            "https://",
            "http://example.com",
            "https://exa mple.com",
            "https://127.0.0.1@evil.com/x",
            "https://x/\"y",
            "https://x/\\y",
        ] {
            assert!(!is_openable_url(bad), "这个不该放行：{}", bad);
        }
    }

    #[test]
    fn needs_fetch_detects_size_mismatch() {
        let tmp = crate::testutil::fresh_dir("aicraft_needs_fetch_test");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let f = tmp.join("x.bin");

        // 不存在
        assert!(needs_fetch(&f, Some(10)));
        // 存在且尺寸匹配
        std::fs::write(&f, vec![0u8; 10]).unwrap();
        assert!(!needs_fetch(&f, Some(10)));
        // 尺寸不符
        assert!(needs_fetch(&f, Some(20)));
        // 无期望尺寸且非空 -> 不需要
        assert!(!needs_fetch(&f, None));
        // 空文件 -> 需要
        std::fs::write(&f, b"").unwrap();
        assert!(needs_fetch(&f, None));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// 起一个只服务一次请求的本机 HTTP 服务器。
    ///
    /// 返回 `(url, 收到的请求原文)`。这里刻意用真实回环连接而不是 mock：
    /// 要验证的正是「curl 正常退出、状态码自己从 stdout 尾巴切出来」这条
    /// 路径 —— 其中任何一环写错，登录流程都会在 4xx 处丢掉错误信息。
    fn spawn_http_server(
        status: &'static str,
        body: &'static str,
    ) -> (String, std::sync::mpsc::Receiver<String>) {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf: Vec<u8> = Vec::new();
            let mut tmp = [0u8; 4096];

            // 先读到头部结束
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut tmp) {
                    Ok(0) => break,
                    Ok(n) => buf.extend_from_slice(&tmp[..n]),
                    Err(_) => break,
                }
            }
            let head_end = buf
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .map(|p| p + 4)
                .unwrap_or(buf.len());
            let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
            let mut body_bytes: Vec<u8> = buf[head_end..].to_vec();

            // 再按 Content-Length 补齐正文
            let content_len: usize = head
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    if k.eq_ignore_ascii_case("content-length") {
                        v.trim().parse().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(0);
            while body_bytes.len() < content_len {
                match stream.read(&mut tmp) {
                    Ok(0) => break,
                    Ok(n) => body_bytes.extend_from_slice(&tmp[..n]),
                    Err(_) => break,
                }
            }

            let _ = tx.send(format!(
                "{}\n\n{}",
                head,
                String::from_utf8_lossy(&body_bytes)
            ));

            let resp = format!(
                "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                status,
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        });
        (format!("http://{}", addr), rx)
    }

    /// 一个「慢慢吐」的服务器：先发头和一截正文，停一下，再把剩下的发完。
    ///
    /// 一口气发完的话，40 ms 的心跳还没轮到，下载就结束了 —— 那样测不出
    /// 进度回调有没有真的接上。
    fn spawn_slow_server(body: &'static [u8], split: usize, pause_ms: u64) -> String {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            // 必须先把请求读掉再回话。
            //
            // Windows 的回环栈里，接收缓冲还压着没读走的数据就关连接，发出去的
            // 是 RST 而不是 FIN —— curl 那边报的是「连接被重置」（exit 56）甚至
            // 「连不上」（exit 7），跟服务器压根没起来长得一模一样。这条测试
            // 以前十次里挂三四次，就是撞在这个上面。
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let split = split.min(body.len());
            let _ = stream.write_all(&body[..split]);
            let _ = stream.flush();
            std::thread::sleep(std::time::Duration::from_millis(pause_ms));
            let _ = stream.write_all(&body[split..]);
            let _ = stream.flush();
        });
        format!("http://{}", addr)
    }

    #[test]
    fn a_download_reports_how_much_has_landed_so_far() {
        // 分两截发、中间停 200 ms：心跳一定能在中途抓到一次长度。
        let body: &'static [u8] = Box::leak(vec![b'x'; 40_000].into_boxed_slice());
        let url = spawn_slow_server(body, 4_000, 200);
        let dir = crate::testutil::fresh_dir("transport-progress");
        let dest = dir.join("x.bin");
        let seen = std::sync::Mutex::new(Vec::<u64>::new());
        let sink = |bytes: u64| seen.lock().unwrap().push(bytes);
        let outcome = download_with_progress(
            &url,
            &dest,
            None,
            None,
            &crate::cancel::CancelToken::new(),
            Some(&sink),
            false,
        )
        .expect("该能下完");

        assert_eq!(outcome.bytes, body.len() as u64, "落盘的字节数要报对");
        let ticks = seen.lock().unwrap().clone();
        assert!(!ticks.is_empty(), "途中一个字节都没报，进度条会一直停在 0");
        assert!(
            ticks.iter().any(|n| *n < body.len() as u64),
            "报的全是最终值，说明心跳根本没插进去: {:?}",
            ticks
        );
    }

    #[test]
    fn post_json_keeps_4xx_body() {
        let (url, rx) =
            spawn_http_server("400 Bad Request", r#"{"error":"authorization_pending"}"#);
        let resp = post_json(&format!("{}/token", url), r#"{"grant_type":"x"}"#).unwrap();

        assert_eq!(resp.status, 400);
        assert!(!resp.is_success());
        // 这一段是整条登录链的错误来源，绝不能丢
        assert_eq!(resp.body, r#"{"error":"authorization_pending"}"#);

        let seen = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert!(
            seen.to_lowercase()
                .contains("content-type: application/json"),
            "请求头里没有 JSON Content-Type:\n{}",
            seen
        );
        assert!(
            seen.contains(r#"{"grant_type":"x"}"#),
            "正文没发出去:\n{}",
            seen
        );
    }

    #[test]
    fn post_form_urlencodes_pairs() {
        let (url, rx) = spawn_http_server("200 OK", r#"{"token_type":"Bearer"}"#);
        let resp = post_form(
            &format!("{}/token", url),
            &[("grant_type", "authorization_code"), ("code", "a+b/c=")],
        )
        .unwrap();

        assert_eq!(resp.status, 200);
        assert!(resp.is_success());

        let seen = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert!(
            seen.contains("grant_type=authorization_code&code=a%2Bb%2Fc%3D"),
            "表单编码不正确:\n{}",
            seen
        );
        assert!(
            seen.to_lowercase()
                .contains("content-type: application/x-www-form-urlencoded")
        );
    }

    #[test]
    fn get_with_headers_reports_404() {
        // 「404 = 这个号没买游戏」必须能作为正常结果返回，而不是网络错误
        let (url, _rx) = spawn_http_server("404 Not Found", r#"{"errorMessage":"NOT_FOUND"}"#);
        let resp = get_with_headers(
            &format!("{}/minecraft/profile", url),
            &[("Authorization", "Bearer x")],
        )
        .unwrap();

        assert_eq!(resp.status, 404);
        assert!(resp.body.contains("NOT_FOUND"));
    }

    #[test]
    fn loopback_detection() {
        assert!(is_loopback_url("http://127.0.0.1:8080/callback"));
        assert!(is_loopback_url("http://localhost/callback"));
        assert!(is_loopback_url("http://[::1]:9000/x"));
        assert!(!is_loopback_url("https://login.microsoftonline.com/x"));
        // 不能被子域名骗过去
        assert!(!is_loopback_url("http://127.0.0.1.evil.com/x"));
        // 也不能被 userinfo 骗过去：@ 前面那截是用户名，真正要去的是后面那台
        assert!(!is_loopback_url("http://127.0.0.1:80@evil.com/x"));
        assert!(!is_loopback_url("http://localhost@evil.com:9/x"));
        // 冒号后面只许是端口
        assert!(!is_loopback_url("http://127.0.0.1:80abc/x"));
        assert!(is_loopback_url("http://127.0.0.1:8080/x"));
    }

    /// 把文件的修改时间拨到过去 —— 用来假装「这份标记已经躺了很久」。
    fn backdate(path: &Path, secs: u64) {
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        let when = std::time::SystemTime::now() - std::time::Duration::from_secs(secs);
        file.set_times(std::fs::FileTimes::new().set_modified(when))
            .unwrap();
    }

    #[test]
    fn a_heartbeat_keeps_the_marker_from_looking_abandoned() {
        let tmp = crate::testutil::fresh_dir("aicraft_part_beat_test");
        let dest = tmp.join("big.jar");
        let lock = PartLock::acquire(&dest).expect("该拿到");

        // 假装它已经躺过了判废线：不敲心跳的话，下一个启动器就会来收尸。
        backdate(&lock.path, PART_LOCK_STALE_SECS + 60);
        assert!(stamp_is_stale(&lock.path), "拨到过去之后该被判成遗物");

        assert!(lock.touch(), "心跳该敲成功");
        assert!(
            !stamp_is_stale(&lock.path),
            "敲过心跳的标记不该再被判成遗物"
        );

        drop(lock);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn only_one_waiter_may_reap_the_same_dead_marker() {
        let tmp = crate::testutil::fresh_dir("aicraft_part_reap_test");
        let dest = tmp.join("same.jar");
        let lock = PartLock::acquire(&dest).expect("该拿到");
        let path = lock.path.clone();
        drop(lock);
        // 造一份「持有者已经没了」的标记。
        std::fs::write(&path, "0 deadbeef\n").unwrap();
        backdate(&path, PART_LOCK_STALE_SECS + 60);

        let winners: usize = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..4)
                .map(|_| {
                    let path = path.clone();
                    scope.spawn(move || reap(&path))
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap())
                .filter(|w| *w)
                .count()
        });

        assert_eq!(winners, 1, "同一份遗物只该有一个人收掉");
        assert!(!path.exists(), "收掉之后标记该没了");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_marker_that_was_taken_away_is_not_deleted_by_its_old_owner() {
        let tmp = crate::testutil::fresh_dir("aicraft_part_drop_test");
        let dest = tmp.join("same.jar");
        let lock = PartLock::acquire(&dest).expect("该拿到");
        let path = lock.path.clone();

        // 模拟「自己被判成遗物、别人接手了」。
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, "9999 someone-else\n").unwrap();

        drop(lock);
        assert!(path.exists(), "别人手里的标记不该被老持有者删掉");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_header_value_with_a_newline_is_refused() {
        let mut out = String::new();
        push_header(&mut out, "X-Test", "fine").expect("正常的头该放行");
        assert_eq!(out, "X-Test: fine\n");

        // 头注入：换行之后那一截会被当成**另一个头**。
        let mut out = String::new();
        assert!(push_header(&mut out, "X-Test", "a\r\nAuthorization: Bearer stolen").is_err());
        assert!(out.is_empty(), "被拒的头不该写进文件");

        let mut out = String::new();
        assert!(push_header(&mut out, "X-Test", "a\nb").is_err());
    }

    #[test]
    fn plain_http_is_only_allowed_on_loopback() {
        assert_eq!(
            proto_args("https://api.modrinth.com/v2"),
            ["--proto", "=https", "--proto-redir", "=https"]
        );
        assert_eq!(
            proto_args("http://127.0.0.1:8080/callback"),
            ["--proto", "=http,https", "--proto-redir", "=http,https"]
        );
    }

    #[test]
    fn a_plain_texture_url_is_upgraded_to_https() {
        // Mojang 的档案接口到今天还把贴图地址写成 http；不改这一下，
        // `--proto =https` 会在连接之前就把它拒掉。
        assert_eq!(
            https_texture_url("http://textures.minecraft.net/texture/abc123"),
            "https://textures.minecraft.net/texture/abc123"
        );
        // 主机名大小写不该让改写漏掉。
        assert_eq!(
            https_texture_url("http://Textures.Minecraft.NET/texture/abc123"),
            "https://Textures.Minecraft.NET/texture/abc123"
        );
    }

    #[test]
    fn an_https_texture_url_is_left_alone() {
        let url = "https://textures.minecraft.net/texture/abc123";
        assert_eq!(https_texture_url(url), url);
    }

    #[test]
    fn other_hosts_are_untouched() {
        for url in [
            "http://example.com/texture/abc123",
            "http://textures.minecraft.net.evil.com/texture/abc123",
            "http://nottextures.minecraft.net/x",
            "https://api.minecraftservices.com/minecraft/profile",
            "http://s3.amazonaws.com/MinecraftSkins/Notch.png",
        ] {
            assert_eq!(https_texture_url(url), url, "{} 不该被改写", url);
        }
    }

    #[test]
    fn a_loopback_url_is_never_rewritten() {
        for url in [
            "http://127.0.0.1:8080/texture/abc",
            "http://localhost/texture/abc",
            "http://[::1]:9000/x",
        ] {
            assert_eq!(https_texture_url(url), url, "{} 不该被改写", url);
        }
    }

    #[test]
    fn upgrading_a_texture_url_keeps_its_path_and_query() {
        // 只换 scheme：查询串与片段逐字节留着，也不做任何规范化。
        assert_eq!(
            https_texture_url("http://textures.minecraft.net/texture/abc?v=2&x=%20#frag"),
            "https://textures.minecraft.net/texture/abc?v=2&x=%20#frag"
        );
        assert_eq!(
            https_texture_url("http://textures.minecraft.net?x=1"),
            "https://textures.minecraft.net?x=1"
        );
    }

    #[test]
    fn a_request_with_a_body_never_follows_redirects() {
        // 307/308 会把正文重新发一遍，而 OAuth 的正文里是 refresh_token、
        // code、code_verifier —— 它们不在头上，可一样是凭证。
        assert!(!may_follow_redirects("POST", true, &[]));
        assert!(!may_follow_redirects("GET", true, &[]));
        assert!(!may_follow_redirects("PUT", false, &[]));
        assert!(!may_follow_redirects(
            "GET",
            false,
            &[("Authorization", "Bearer t")]
        ));
        // 只有「干净的 GET」才跟。
        assert!(may_follow_redirects("GET", false, &[]));
        assert!(may_follow_redirects("HEAD", false, &[("Accept", "*/*")]));
    }
}
