//! 检查并更新已经装好的模组。
//!
//! 认模组的办法是**按文件哈希反查**：Modrinth 的 `/v2/version_files` 收一组
//! SHA-1，回来的是每个文件属于哪个项目、哪一版。这样不需要模组自己声明什么，
//! 也不需要玩家手动关联——jar 在盘上，就能认出来。
//!
//! 反查不到的（自己编译的、改过的、别处下的）一律标成「不认得」，不猜、
//! 也不动它们。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::cancel::CancelToken;
use crate::json::{self, Json};
use crate::loader::MODRINTH_API;
use crate::modrinth::{self, ProjectKind};

/// 一次反查 / 补名字最多塞多少个。Modrinth 的上限是 100。
const BATCH: usize = 100;

/// 同时问几个项目的版本列表。
///
/// 每个项目要单独发一次请求（Modrinth 没有「批量问最新版」的接口），
/// 52 个模组串行要十几秒；8 路并发把这段压到两秒左右，再高容易撞限流。
const WORKERS: usize = 8;

/// 读文件算指纹时每块读多少字节：块大了取消要等更久，块小了系统调用变多。
const HASH_CHUNK: usize = 64 * 1024;

// 单个文件进度条上的阶段刻度（0.0–1.0）：
// 算指纹 0–30%，批量反查 30–45%，补项目名 45–60%，查最新版 60–95%，查完 100%。
const HASH_HI: f32 = 0.30;
const INFO_LO: f32 = 0.45;
const LATEST_LO: f32 = 0.60;

/// 一个已装模组的检查结果。
#[derive(Debug, Clone)]
pub struct Check {
    /// 盘上那个 jar
    pub path: PathBuf,
    pub filename: String,
    /// 项目名（界面显示「Sodium」而不是一串 id）；认不出时为 `None`
    pub title: Option<String>,
    /// 项目在 Modrinth 上的短名，如 `sodium`。查中文名（用来起文件名）要靠它；
    /// 认不出时为 `None`
    pub slug: Option<String>,
    /// 现在这一版的版本号
    pub current: Option<String>,
    /// 能装的最新版；`None` = 没有新版，或者压根认不出
    pub latest: Option<Latest>,
    /// 这个条件下（加载器 + 游戏版本）到底有没有能装的版本。
    ///
    /// 和 `latest` 不是一回事：`latest` 回答「要不要换」，这里回答「这个模组
    /// 在新版本上还能不能存在」。跨大版本升级时两者会分开——能装、但装不了新版
    /// 的，说明它压根没有支持新游戏版本的版本；而 `latest` 只有 `None`，看不出
    /// 是「已经最新」还是「一个能用的都没有」。
    ///
    /// 问不到（网络、限流）时保持 `true`：宁可多带一个模组，也不要因为一次
    /// 请求失败就替玩家把它丢掉。
    pub available: bool,
}

/// 可以装上去的那一版。
#[derive(Debug, Clone)]
pub struct Latest {
    pub version_number: String,
    pub file: modrinth::ModFile,
}

impl Check {
    /// 认出来了、而且确实有新版。
    pub fn is_update(&self) -> bool {
        self.latest.is_some()
    }

    /// 认得出这个文件属于哪个项目。
    pub fn is_known(&self) -> bool {
        self.title.is_some()
    }
}

/// 扫描时某个文件走到了哪一步。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanStage {
    /// 正在读文件算 SHA-1 指纹
    Hashing,
    /// 正在向 Modrinth 批量反查来源
    Lookup,
    /// 正在补项目名
    Info,
    /// 正在查适用这份实例的最新版
    Latest,
    /// 这一份查完了（认不出、读不了、已最新、有新版都算）
    Done,
}

/// 单个文件的进度事件。
///
/// `fraction` 是**这一份文件自己**的完成度（0.0–1.0），同一文件的事件按时间
/// 单调不减：算指纹 0–0.30、反查 0.30–0.45、补名 0.45–0.60、查最新版 0.60–0.95、
/// 完成记 1.0。`done` 为真表示这一份已经结束。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FileProgress {
    /// 在传入 `files` 里的下标
    pub index: usize,
    pub stage: ScanStage,
    pub fraction: f32,
    pub done: bool,
}

/// [`scan_with_progress`] 的结果。
#[derive(Debug, Clone)]
pub struct ScanOutcome {
    pub checks: Vec<Check>,
    /// 被取消时为真：`checks` 只是半截，调用方不应拿它更新界面。
    pub cancelled: bool,
}

/// 扫一遍这些 jar，问出哪些能更新。
///
/// `loaders` / `game_version` 是**这一份实例**的条件，用来筛「能装的新版」。
/// `on_progress` 收到 `(已完成, 总数, 当前在做什么)`。
pub fn scan<F>(
    files: &[PathBuf],
    loaders: &[String],
    game_version: &str,
    on_progress: F,
) -> Vec<Check>
where
    F: FnMut(usize, usize, &str),
{
    scan_with_progress(
        files,
        loaders,
        game_version,
        &CancelToken::new(),
        on_progress,
        |_| {},
    )
    .checks
}

/// 同 [`scan`]，但可以被 [`CancelToken`] 打断，并逐个文件上报真实进度。
///
/// `on_progress` 仍只在阶段边界报 `(已完成, 总数, 说明)`；`on_file` 在每个文件
/// 进入新阶段、算指纹的字节进度每前进约 4%、以及这一份查完时触发。取消在
/// 每个文件开头、每块哈希读取、每次网络请求前后都会检查；正在进行的单次
/// HTTP 请求无法打断，但返回后会立刻退出，不再发后续请求。
pub fn scan_with_progress<F, G>(
    files: &[PathBuf],
    loaders: &[String],
    game_version: &str,
    cancel: &CancelToken,
    mut on_progress: F,
    mut on_file: G,
) -> ScanOutcome
where
    F: FnMut(usize, usize, &str),
    G: FnMut(FileProgress),
{
    let total = files.len();
    let mut checks: Vec<Check> = files
        .iter()
        .map(|path| Check {
            path: path.clone(),
            filename: file_name(path),
            title: None,
            slug: None,
            current: None,
            latest: None,
            available: true,
        })
        .collect();
    if total == 0 {
        return ScanOutcome {
            checks,
            cancelled: false,
        };
    }
    if cancel.is_cancelled() {
        return ScanOutcome {
            checks,
            cancelled: true,
        };
    }

    // 一、算哈希（纯磁盘活，不联网）
    on_progress(0, total, "正在计算文件指纹");
    let mut hashes: Vec<String> = Vec::with_capacity(total);
    let mut hash_owner: Vec<usize> = Vec::with_capacity(total);
    // 每个文件自己算出来的指纹，最后一步要用它判断「最新版是不是就是这个文件」
    let mut hash_at: HashMap<usize, String> = HashMap::new();
    for (index, check) in checks.iter().enumerate() {
        if cancel.is_cancelled() {
            return ScanOutcome {
                checks,
                cancelled: true,
            };
        }
        emit_file(&mut on_file, index, ScanStage::Hashing, 0.0);
        let outcome = hash_file(&check.path, cancel, &mut |fraction| {
            emit_file(
                &mut on_file,
                index,
                ScanStage::Hashing,
                HASH_HI * fraction.clamp(0.0, 1.0),
            );
        });
        match outcome {
            HashOutcome::Cancelled => {
                return ScanOutcome {
                    checks,
                    cancelled: true,
                };
            }
            // 读不了的文件跳过，不拖垮整轮检查；进度上按「已结束」记，认不出。
            HashOutcome::Unreadable => {
                emit_file(&mut on_file, index, ScanStage::Done, 1.0);
                continue;
            }
            HashOutcome::Done(sha1) => {
                emit_file(&mut on_file, index, ScanStage::Lookup, HASH_HI);
                hash_at.insert(index, sha1.clone());
                hashes.push(sha1);
                hash_owner.push(index);
            }
        }
    }

    // 二、批量反查哈希 → 项目 + 当前版本
    on_progress(0, total, "正在向 Modrinth 反查模组来源");
    let mut project_of: HashMap<usize, String> = HashMap::new();
    for (chunk_at, chunk) in hashes.chunks(BATCH).enumerate() {
        if cancel.is_cancelled() {
            return ScanOutcome {
                checks,
                cancelled: true,
            };
        }
        let body = format!(
            "{{\"hashes\":[{}],\"algorithm\":\"sha1\"}}",
            chunk
                .iter()
                .map(|h| format!("\"{}\"", h))
                .collect::<Vec<_>>()
                .join(",")
        );
        // 一批失败就跳过这一批：宁可认不出，也不要把已查到的作废
        let response = crate::transport::post_json(&crate::modslug::lookup_url(), &body);
        if cancel.is_cancelled() {
            return ScanOutcome {
                checks,
                cancelled: true,
            };
        }
        let root = response
            .ok()
            .filter(|response| response.is_success())
            .and_then(|response| json::parse(&response.body).ok());
        let Some(root) = root else {
            // 整批没问成：这一批的文件都认不出，按完成处理
            for offset in 0..chunk.len() {
                let index = hash_owner[chunk_at * BATCH + offset];
                emit_file(&mut on_file, index, ScanStage::Done, 1.0);
            }
            continue;
        };
        for (offset, hash) in chunk.iter().enumerate() {
            let index = hash_owner[chunk_at * BATCH + offset];
            let project_id = root
                .get(hash)
                .and_then(|item| item.get("project_id"))
                .and_then(Json::as_str);
            let Some(project_id) = project_id else {
                emit_file(&mut on_file, index, ScanStage::Done, 1.0);
                continue;
            };
            let item = root.get(hash);
            checks[index].current = item
                .and_then(|item| item.get("version_number"))
                .and_then(Json::as_str)
                .map(str::to_string);
            project_of.insert(index, project_id.to_string());
            if checks[index].title.is_none() {
                // 先拿项目 id 顶着，下面补到真名字再换
                checks[index].title = Some(project_id.to_string());
            }
            emit_file(&mut on_file, index, ScanStage::Info, INFO_LO);
        }
    }
    if project_of.is_empty() {
        on_progress(total, total, "未能识别出来自 Modrinth 的模组");
        return ScanOutcome {
            checks,
            cancelled: false,
        };
    }

    // 三、补项目名（界面要显示名字，不是一串 id）
    let mut unique: Vec<String> = project_of.values().cloned().collect();
    unique.sort();
    unique.dedup();
    if cancel.is_cancelled() {
        return ScanOutcome {
            checks,
            cancelled: true,
        };
    }
    let info = crate::modslug::project_info(&unique);
    if cancel.is_cancelled() {
        return ScanOutcome {
            checks,
            cancelled: true,
        };
    }
    for (index, id) in &project_of {
        if let Some(project) = info.get(id) {
            checks[*index].title = Some(project.title.clone());
            checks[*index].slug = Some(project.slug.clone());
        }
    }

    // 四、逐个项目问「适合这份实例的最新版」，8 路并发
    //
    // 注意：Modrinth 的「最新」是「这个项目最近发布的那一版」，不等于
    // 「比你手上这版新」。同一个版本号重新打包、或者你装的就是最新版时，
    // 它照样会返回一条和现在一模一样的记录。所以这里必须自己比一次，
    // 否则界面上会把 39 个已经最新的模组全标成「有新版」。
    on_progress(0, total, "正在查询各项目的最新版本");
    let mut owners: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, id) in &project_of {
        owners.entry(id.clone()).or_default().push(*index);
    }
    for indices in owners.values() {
        for index in indices {
            emit_file(&mut on_file, *index, ScanStage::Latest, LATEST_LO);
        }
    }
    let mut resolved = vec![false; total];
    let _results = fetch_latest_stream(&unique, loaders, game_version, cancel, |project_id, reach| {
        let Some(indices) = owners.get(project_id) else {
            return;
        };
        for &index in indices {
            match &reach {
                // 问成了，但这个条件下一个能装的版本都没有
                Reach::Empty => checks[index].available = false,
                // 没问成：不下结论
                Reach::Failed => {}
                Reach::Newest(latest) => {
                    if is_newer(
                        checks[index].current.as_deref(),
                        hash_at.get(&index).map(String::as_str),
                        latest,
                    ) {
                        checks[index].latest = Some(latest.clone());
                    }
                }
            }
            resolved[index] = true;
            emit_file(&mut on_file, index, ScanStage::Done, 1.0);
        }
    });
    if cancel.is_cancelled() {
        return ScanOutcome {
            checks,
            cancelled: true,
        };
    }
    // 极端情况（工作线程没送回来结果）：这些文件仍按「查完」收尾，不留半截进度。
    for index in project_of.keys() {
        if !resolved[*index] {
            emit_file(&mut on_file, *index, ScanStage::Done, 1.0);
        }
    }

    on_progress(total, total, "检查已完成");
    ScanOutcome {
        checks,
        cancelled: false,
    }
}

fn emit_file<G>(on_file: &mut G, index: usize, stage: ScanStage, fraction: f32)
where
    G: FnMut(FileProgress),
{
    on_file(FileProgress {
        index,
        stage,
        fraction: fraction.clamp(0.0, 1.0),
        done: stage == ScanStage::Done,
    });
}

enum HashOutcome {
    Done(String),
    Unreadable,
    Cancelled,
}

/// 流式算一个文件的 SHA-1：每读一块看一眼取消开关，并上报这一份的字节进度。
///
/// 进度按整百分比每前进约 4% 报一次（外加收尾的 1.0），大文件也不会把
/// 界面消息队列刷爆。`fraction` 是 0.0–1.0。
fn hash_file(
    path: &Path,
    cancel: &CancelToken,
    on_fraction: &mut dyn FnMut(f32),
) -> HashOutcome {
    use std::io::Read;

    let Ok(mut file) = std::fs::File::open(path) else {
        return HashOutcome::Unreadable;
    };
    let size = file.metadata().ok().map(|m| m.len()).unwrap_or(0);
    let mut hasher = crate::sha1::Sha1Stream::new();
    let mut buf = vec![0u8; HASH_CHUNK];
    let mut read_total: u64 = 0;
    let mut last_bucket: i32 = -1;
    loop {
        if cancel.is_cancelled() {
            return HashOutcome::Cancelled;
        }
        let n = match file.read(&mut buf) {
            Ok(n) => n,
            Err(_) => return HashOutcome::Unreadable,
        };
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        read_total += n as u64;
        let fraction = if size > 0 {
            (read_total as f64 / size as f64).clamp(0.0, 1.0) as f32
        } else {
            1.0
        };
        // 整百分比每前进 4% 才报一次：一条 30% 的哈希段约 25 个事件
        let bucket = ((fraction * 100.0).floor() as i32) / 4;
        if bucket != last_bucket {
            last_bucket = bucket;
            on_fraction(fraction);
        }
    }
    if last_bucket < 25 {
        on_fraction(1.0);
    }
    HashOutcome::Done(hasher.finish_hex())
}

/// 「这一版」和「现在盘上那个文件」不是同一份吗？
///
/// 有两道判据，任一命中都算「已经是最新」：
/// 1. 文件哈希一样 —— 同一个字节流，换了个文件名也不算更新；
/// 2. 版本号一样 —— 作者重新打过包（哈希变了）但版本号没动，那是修包不是升级。
fn is_newer(current_version: Option<&str>, current_hash: Option<&str>, latest: &Latest) -> bool {
    if let (Some(a), Some(b)) = (latest.file.sha1.as_deref(), current_hash) {
        if a.eq_ignore_ascii_case(b) {
            return false;
        }
    }
    !current_version.is_some_and(|cur| cur == latest.version_number)
}


/// 一次版本查询的结果。
///
/// 必须把「一个都没有」和「没问成」分开：前者是「这个模组在新版本上不存在」，
/// 后者是「我还不知道」。前者可以据此不带过去，后者不行。
#[derive(Debug, Clone)]
enum Reach {
    Newest(Latest),
    /// 问成了，列表是空的。
    Empty,
    /// 网络、限流、解析失败——问都没问成。
    Failed,
}

/// 并发地把每个项目的最新版取回来，**每回来一个就交给 `on_result` 一个**。
///
/// 和一次性等全部 `join` 完不同，这里主线程守着一条通道：哪个项目的请求先
/// 回来，哪个项目对应的文件就先在界面上画满。取消时每个工作线程最多等手上
/// 那一次请求返回（单次请求有超时上限），回来先看取消开关，不再发下一个，
/// 也不把结果送出来。
fn fetch_latest_stream<F>(
    ids: &[String],
    loaders: &[String],
    game_version: &str,
    cancel: &CancelToken,
    mut on_result: F,
) -> HashMap<String, Reach>
where
    F: FnMut(&str, Reach),
{
    let mut out = HashMap::new();
    if ids.is_empty() {
        return out;
    }
    let workers = WORKERS.min(ids.len()).max(1);
    let chunks: Vec<&[String]> = if ids.len() <= workers {
        ids.chunks(1).collect()
    } else {
        // 连续分块：每个线程拿一段，末端那一两块少一点无所谓
        let per = ids.len().div_ceil(workers);
        ids.chunks(per.max(1)).collect()
    };

    std::thread::scope(|scope| {
        let (tx, rx) = std::sync::mpsc::channel::<(String, Reach)>();
        for chunk in chunks {
            let tx = tx.clone();
            let cancel = cancel.clone();
            scope.spawn(move || {
                for id in chunk {
                    if cancel.is_cancelled() {
                        break;
                    }
                    let reach = newest_for(id, loaders, game_version);
                    // 单次请求打断不了；回来先看取消，取消了就不再往下送
                    if cancel.is_cancelled() {
                        break;
                    }
                    if tx.send((id.clone(), reach)).is_err() {
                        break;
                    }
                }
            });
        }
        // 主线程自己那份发送端要丢掉，否则 rx 永远等不到「全部结束」
        drop(tx);
        for (id, reach) in rx {
            on_result(&id, reach.clone());
            out.insert(id, reach);
        }
    });
    out
}

/// 这个项目在这份实例上能装的最新版。
///
/// 服务端已按发布时间倒序给，取第一条带可用文件的就是最新版。
fn newest_for(project_id: &str, loaders: &[String], game_version: &str) -> Reach {
    let mut url = format!(
        "{}/project/{}/version",
        MODRINTH_API,
        project_id
    );
    let mut query: Vec<String> = Vec::new();
    if !loaders.is_empty() {
        let list: Vec<String> = loaders.iter().map(|l| format!("\"{}\"", l)).collect();
        query.push(format!(
            "loaders={}",
            crate::codec::urlencode(&format!("[{}]", list.join(",")))
        ));
    }
    if !game_version.is_empty() {
        query.push(format!(
            "game_versions={}",
            crate::codec::urlencode(&format!("[\"{}\"]", game_version))
        ));
    }
    if !query.is_empty() {
        url.push('?');
        url.push_str(&query.join("&"));
    }
    let Ok(text) = crate::transport::fetch_text(&url) else {
        return Reach::Failed;
    };
    let Ok(list) = modrinth::parse_versions(&text, ProjectKind::Mod) else {
        return Reach::Failed;
    };
    // 一个带文件的版本都没有：要么这个模组压根没发过支持新版本的版本，要么
    // 发了但文件没上传。两种都算「这里拿不到能装的」，不带过去。
    match list.into_iter().find_map(|v| v.file.map(|file| (v.version_number, file))) {
        Some((version_number, file)) => Reach::Newest(Latest {
            version_number,
            file,
        }),
        None => Reach::Empty,
    }
}

/// [`replace_with_progress`] 的失败原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplaceError {
    /// 用户取消：旧文件原样保留，`.part` 留给下次续传。
    Cancelled,
    /// 其它失败（下载、校验、落盘）。
    Failed(String),
}

impl ReplaceError {
    pub fn is_cancelled(&self) -> bool {
        matches!(self, ReplaceError::Cancelled)
    }
}

impl std::fmt::Display for ReplaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReplaceError::Cancelled => write!(f, "已取消"),
            ReplaceError::Failed(message) => write!(f, "{}", message),
        }
    }
}

/// 把新版换上：下载到临时名，成了再删旧的。
///
/// **先下后删**：下载失败时旧文件还在，这一份实例不会变成缺一个模组的样子。
/// 新旧文件名相同时（作者不常改文件名）直接覆盖，不走删除。
///
/// `chinese` 是落盘时要加在文件名前面的中文名；旧文件没有前缀、新文件有，
/// 于是名字必然不同，会走「装好新的再删旧的」那条路。想删掉前缀（比如
/// 百科改了名）就传 `None`。
pub fn replace(old: &Path, latest: &Latest, chinese: Option<&str>) -> Result<PathBuf, String> {
    replace_with_progress(old, latest, chinese, &CancelToken::new(), None).map_err(|e| e.to_string())
}

/// 同 [`replace`]，但可以被 [`CancelToken`] 打断，并把下载字节进度报给 `on_bytes`。
///
/// 下载仍走 `transport` 的 `.part` + 校验 + 改名：取消时 curl 子进程被杀掉，
/// `.part` 留着下次续传，目标文件（以及同名的旧 jar）不会被换成半截内容。
/// `on_bytes` 收到的是当前文件 `.part` 的累计字节数（断点续传时从已有长度接着数）。
pub fn replace_with_progress(
    old: &Path,
    latest: &Latest,
    chinese: Option<&str>,
    cancel: &CancelToken,
    on_bytes: Option<&(dyn Fn(u64) + Send + Sync)>,
) -> Result<PathBuf, ReplaceError> {
    if cancel.is_cancelled() {
        return Err(ReplaceError::Cancelled);
    }
    let dir = old
        .parent()
        .ok_or_else(|| ReplaceError::Failed("无法确定模组所在目录".to_string()))?;
    let target = dir.join(modrinth::titled_filename(&latest.file.filename, chinese));
    let same_name = target == old;

    let outcome = crate::transport::download_with_progress(
        &latest.file.url,
        &target,
        latest.file.sha1.as_deref(),
        None,
        cancel,
        on_bytes,
        false,
    )
    .map_err(|e| {
        if e.is_cancelled() || cancel.is_cancelled() {
            ReplaceError::Cancelled
        } else {
            ReplaceError::Failed(format!("下载 {} 失败：{}", latest.file.filename, e))
        }
    })?;
    // 下载很快时心跳可能一次都没轮到（或只采到中途值）：成功后再报一次最终字节数，
    // 让进度条能走到 100%、速度表也有收尾样本。
    if let Some(sink) = on_bytes {
        sink(outcome.bytes);
    }

    if !same_name {
        // 新文件已经落好，这时候删旧的才安全
        if let Err(e) = std::fs::remove_file(old) {
            // 删不掉不算失败：新版能用，只是多留了一个旧 jar。
            // 但得让调用方知道，日志里要留一句。
            crate::logging::warn(format!(
                "{} 已装好，但旧的 {} 删不掉: {}",
                latest.file.filename,
                old.display(),
                e
            ));
        }
    }
    Ok(target)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn latest(version: &str, filename: &str) -> Latest {
        Latest {
            version_number: version.to_string(),
            file: modrinth::ModFile {
                version_number: version.to_string(),
                url: "https://example.invalid/x.jar".to_string(),
                filename: filename.to_string(),
                sha1: None,
                size: None,
            },
        }
    }

    fn check(title: Option<&str>, latest: Option<Latest>) -> Check {
        Check {
            path: PathBuf::from("mods/a.jar"),
            filename: "a.jar".to_string(),
            title: title.map(str::to_string),
            slug: None,
            current: title.map(|_| "0.5.0".to_string()),
            latest,
            available: true,
        }
    }

    #[test]
    fn a_known_jar_with_a_newer_version_is_an_update() {
        let c = check(Some("Sodium"), Some(latest("0.6.0", "sodium-0.6.0.jar")));
        assert!(c.is_update());
        assert!(c.is_known());
        assert_eq!(c.latest.as_ref().unwrap().version_number, "0.6.0");
    }

    #[test]
    fn an_unknown_jar_is_neither_known_nor_updatable() {
        let c = check(None, None);
        assert!(!c.is_update());
        assert!(!c.is_known());
    }

    #[test]
    fn a_known_jar_already_at_the_newest_is_not_an_update() {
        let c = check(Some("Sodium"), None);
        assert!(!c.is_update());
        assert!(c.is_known());
    }


    fn with_sha1(version: &str, sha1: &str) -> Latest {
        let mut l = latest(version, "x.jar");
        l.file.sha1 = Some(sha1.to_string());
        l
    }

    #[test]
    fn the_same_file_is_never_an_update() {
        // 这篇实测打脸过：Modrinth 的「最新」是「最近发布的」，
        // 不是「比你这版新」，所以哈希一样时必须判成不用更新
        let l = with_sha1("26.3.159+fabric", "abc123");
        assert!(!is_newer(
            Some("26.3.159+fabric"),
            Some("ABC123"),
            &l
        ));
    }

    #[test]
    fn a_repack_with_the_same_number_is_not_an_update() {
        // 作者重新打包了（哈希变了），版本号没动：那是修包，不打扰玩家
        let l = with_sha1("1.46.0", "newhash");
        assert!(!is_newer(Some("1.46.0"), Some("oldhash"), &l));
    }

    #[test]
    fn a_different_version_is_an_update() {
        let l = with_sha1("1.83.2", "newhash");
        assert!(is_newer(Some("1.82.4"), Some("oldhash"), &l));
    }

    #[test]
    fn without_any_hash_we_fall_back_on_the_version_number() {
        let l = latest("2.0.0", "x.jar");
        assert!(is_newer(Some("1.0.0"), None, &l));
        assert!(!is_newer(Some("2.0.0"), None, &l));
        // 连当前版本都不知道：只能当它有新版，让玩家自己看
        assert!(is_newer(None, None, &l));
    }

    #[test]
    fn the_whole_scan_of_nothing_is_empty_not_an_error() {
        let checks = scan(&[], &["fabric".to_string()], "1.21.1", |_, _, _| {});
        assert!(checks.is_empty());
    }

    #[test]
    fn a_pre_cancelled_scan_returns_early_and_flags_cancelled() {
        let dir = crate::testutil::fresh_dir("modupdate-pre-cancel");
        let jar = dir.join("sodium.jar");
        std::fs::write(&jar, b"not really a jar").unwrap();
        let token = CancelToken::new();
        token.cancel();
        let mut events: Vec<FileProgress> = Vec::new();
        let mut phases: Vec<String> = Vec::new();
        let outcome = scan_with_progress(
            std::slice::from_ref(&jar),
            &["fabric".to_string()],
            "1.21.1",
            &token,
            |_, _, text| phases.push(text.to_string()),
            |event| events.push(event),
        );
        assert!(outcome.cancelled, "预先取消的扫描应标记 cancelled");
        assert_eq!(outcome.checks.len(), 1);
        assert!(outcome.checks[0].latest.is_none(), "取消的扫描不该给出更新结论");
        assert!(events.is_empty(), "取消后不应再上报文件进度：{events:?}");
        assert!(phases.is_empty(), "取消后不应再上报阶段进度：{phases:?}");
    }

    #[test]
    fn unreadable_files_finish_as_done_with_monotonic_progress() {
        let dir = crate::testutil::fresh_dir("modupdate-missing");
        let files = vec![dir.join("missing-a.jar"), dir.join("missing-b.jar")];
        let mut events: Vec<FileProgress> = Vec::new();
        let mut phases: Vec<(usize, usize, String)> = Vec::new();
        let outcome = scan_with_progress(
            &files,
            &["fabric".to_string()],
            "1.21.1",
            &CancelToken::new(),
            |done, total, text| phases.push((done, total, text.to_string())),
            |event| events.push(event),
        );
        assert!(!outcome.cancelled);
        assert_eq!(outcome.checks.len(), 2);
        // 读不了的文件仍按原语义留成「认不出」，不会冒出更新
        assert!(outcome.checks.iter().all(|c| c.latest.is_none() && !c.is_update()));
        for index in 0..2 {
            let own: Vec<&FileProgress> = events.iter().filter(|e| e.index == index).collect();
            assert!(!own.is_empty(), "文件 {index} 一个进度事件都没有");
            let mut last = 0.0f32;
            for event in &own {
                assert!(
                    event.fraction + 1e-6 >= last,
                    "文件 {index} 进度倒退了：{last} → {}",
                    event.fraction
                );
                assert!((0.0..=1.0).contains(&event.fraction));
                last = event.fraction;
            }
            let final_event = own.last().unwrap();
            assert!(final_event.done, "文件 {index} 应以 done 收尾");
            assert_eq!(final_event.stage, ScanStage::Done);
            assert_eq!(final_event.fraction, 1.0);
        }
        assert!(
            phases.iter().any(|(d, t, text)| d == t && text.contains("未能识别")),
            "阶段进度应保留原有收尾文案：{phases:?}"
        );
    }

    #[test]
    fn cancelling_while_hashing_stops_before_any_lookup() {
        let dir = crate::testutil::fresh_dir("modupdate-cancel-hash");
        let jar = dir.join("big.jar");
        // 1 MB：至少十几块，足够在读到第一块之后把取消开关按下去
        std::fs::write(&jar, vec![0x5Au8; 1024 * 1024]).unwrap();
        let token = CancelToken::new();
        let mut events: Vec<FileProgress> = Vec::new();
        let outcome = scan_with_progress(
            std::slice::from_ref(&jar),
            &["fabric".to_string()],
            "1.21.1",
            &token,
            |_, _, _| {},
            |event| {
                if event.stage == ScanStage::Hashing && event.fraction > 0.0 {
                    token.cancel();
                }
                events.push(event);
            },
        );
        assert!(outcome.cancelled, "算指纹途中取消应标记 cancelled");
        assert!(outcome.checks[0].latest.is_none());
        assert!(events.iter().all(|e| !e.done), "取消后不应有文件被标成完成：{events:?}");
        let mut last = 0.0f32;
        for event in &events {
            assert!(event.fraction + 1e-6 >= last);
            assert!(event.fraction < 1.0, "取消发生在第一块之后，不该走到 1.0");
            last = event.fraction;
        }
        assert!(
            events.iter().all(|e| e.stage == ScanStage::Hashing),
            "取消发生在哈希阶段，不该进入反查/查询：{events:?}"
        );
    }

    #[test]
    fn hash_file_reports_monotonic_byte_progress_and_can_cancel() {
        let dir = crate::testutil::fresh_dir("modupdate-hash-progress");
        let jar = dir.join("chunky.jar");
        let data: Vec<u8> = (0..(1024 * 1024)).map(|i| (i % 251) as u8).collect();
        std::fs::write(&jar, &data).unwrap();

        let mut fractions: Vec<f32> = Vec::new();
        let outcome = hash_file(&jar, &CancelToken::new(), &mut |f| fractions.push(f));
        match outcome {
            HashOutcome::Done(sha1) => assert_eq!(sha1, crate::sha1::sha1_hex(&data)),
            _ => panic!("完整读取应算完指纹"),
        }
        assert!(fractions.len() >= 2, "大文件应报出多个进度点：{fractions:?}");
        let mut last = 0.0f32;
        for f in &fractions {
            assert!(*f + 1e-6 >= last, "哈希进度倒退：{last} → {f}");
            assert!((0.0..=1.0).contains(f));
            last = *f;
        }
        assert_eq!(*fractions.last().unwrap(), 1.0, "最后应报完成 1.0");

        // 第一块之后取消：立刻返回 Cancelled，不再往下读
        let token = CancelToken::new();
        let mut seen: Vec<f32> = Vec::new();
        let outcome = hash_file(&jar, &token, &mut |f| {
            token.cancel();
            seen.push(f);
        });
        assert!(matches!(outcome, HashOutcome::Cancelled));
        assert_eq!(seen.len(), 1, "取消后不应再上报后续进度：{seen:?}");
        assert!(seen[0] < 1.0, "取消发生在读完整个文件之前");
    }

    /// 本地回环文件服务器：先发头和一截正文，停一下再把剩下的发完。
    ///
    /// 一口气发完的话，40 ms 的心跳还没轮到下载就结束了，测不出进度回调；
    /// 也测不出「下载到一半取消」。
    fn spawn_file_server(body: &'static [u8], split: usize, pause_ms: u64) -> String {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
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

    fn download_latest(url: String, filename: &str, body: &[u8]) -> Latest {
        let mut l = latest("2.0.0", filename);
        l.file.url = url;
        l.file.sha1 = Some(crate::sha1::sha1_hex(body));
        l.file.size = Some(body.len() as u64);
        l
    }

    #[test]
    fn replace_with_progress_reports_bytes_then_swaps_the_old_jar() {
        let body: &'static [u8] = Box::leak(vec![b'n'; 60_000].into_boxed_slice());
        let url = spawn_file_server(body, 10_000, 160);
        let dir = crate::testutil::fresh_dir("modupdate-replace-ok");
        let old = dir.join("old-sodium.jar");
        std::fs::write(&old, b"old jar bytes").unwrap();
        let latest = download_latest(url, "sodium-2.0.0.jar", body);

        let ticks = std::sync::Mutex::new(Vec::<u64>::new());
        let sink = |bytes: u64| ticks.lock().unwrap().push(bytes);
        let target = replace_with_progress(&old, &latest, None, &CancelToken::new(), Some(&sink))
            .expect("该能下完并替换");

        assert_eq!(target, dir.join("sodium-2.0.0.jar"));
        assert_eq!(std::fs::read(&target).unwrap(), body, "新文件内容应是完整的新版");
        assert!(!old.exists(), "新版落盘后旧 jar 应被删掉");
        let seen = ticks.lock().unwrap().clone();
        assert!(!seen.is_empty(), "下载途中应报过字节进度");
        assert_eq!(*seen.last().unwrap(), body.len() as u64, "最后一次应报完整字节数");
        assert!(
            seen.iter().any(|n| *n < body.len() as u64),
            "全是最终值说明心跳没插进去：{seen:?}"
        );
        let mut last = 0u64;
        for n in &seen {
            assert!(*n >= last, "已落盘字节不应倒退：{last} → {n}");
            last = *n;
        }
    }

    #[test]
    fn a_cancelled_replace_keeps_the_old_jar_and_never_publishes_a_partial_file() {
        let body: &'static [u8] = Box::leak(vec![b'p'; 300_000].into_boxed_slice());
        // 先发 60 KB 再停 4 秒：足够让心跳看到字节并按下取消
        let url = spawn_file_server(body, 60_000, 4_000);
        let dir = crate::testutil::fresh_dir("modupdate-replace-cancel");
        let old = dir.join("old-sodium.jar");
        std::fs::write(&old, b"old jar bytes").unwrap();
        let latest = download_latest(url, "sodium-2.0.0.jar", body);
        let token = CancelToken::new();
        let started = std::time::Instant::now();
        let outcome = replace_with_progress(&old, &latest, None, &token, Some(&|bytes: u64| {
            if bytes > 0 {
                token.cancel();
            }
        }));

        assert!(
            matches!(outcome, Err(ReplaceError::Cancelled)),
            "下载途中取消应返回 Cancelled：{outcome:?}"
        );
        assert!(
            started.elapsed() < std::time::Duration::from_secs(3),
            "取消后应在心跳周期内收手，而不是等服务端把 4 秒拖完：{:?}",
            started.elapsed()
        );
        assert!(old.exists(), "取消后旧 jar 必须原样还在");
        assert_eq!(std::fs::read(&old).unwrap(), b"old jar bytes", "旧 jar 内容不能被动过");
        let target = dir.join("sodium-2.0.0.jar");
        assert!(!target.exists(), "取消后不能留下一个名叫正式 jar 的半截文件");
        assert!(!dir.join("sodium-2.0.0.jar.part.lock").exists(), "取消后应释放 .part 锁");
    }

    #[test]
    fn a_pre_cancelled_replace_touches_nothing() {
        let dir = crate::testutil::fresh_dir("modupdate-replace-pre-cancel");
        let old = dir.join("old.jar");
        std::fs::write(&old, b"old jar bytes").unwrap();
        let latest = download_latest(
            "http://127.0.0.1:9/never-connected.jar".to_string(),
            "new.jar",
            b"whatever",
        );
        let token = CancelToken::new();
        token.cancel();
        let called = std::sync::atomic::AtomicUsize::new(0);
        let sink = |_: u64| {
            called.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        };
        let outcome = replace_with_progress(&old, &latest, None, &token, Some(&sink));
        assert!(matches!(outcome, Err(ReplaceError::Cancelled)));
        assert_eq!(called.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(std::fs::read(&old).unwrap(), b"old jar bytes");
        assert!(!dir.join("new.jar").exists());
    }
}
