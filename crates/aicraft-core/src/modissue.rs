//! 启动失败时替玩家读一遍现场。
//!
//! 模组冲突、缺少前置这类问题在游戏眼里不是「崩溃」，而是**加载器直接拒绝
//! 启动**：进程一秒内就退掉，窗口从未出现，盘上留下 `logs/latest.log` 或者
//! 一份 `crash-reports/crash-*.txt`。玩家看到的现象是「点了启动，什么都没
//! 发生」——这比报错更让人无从下手。
//!
//! 这个模块只做一件事：把日志里那段人能看懂的原因抽出来，整理成中文，连同
//! 「该怎么办」一起交给界面。它不弹窗、不联网、不改任何文件。
//!
//! 为什么不直接靠退出码：Java 退出码对「模组没装全」和「显卡驱动炸了」是
//! 同一个 1，没有区分度。文字才是唯一可靠的信号。
//!
//! 为什么要把英文句子拆成结构再重写：加载器原话是
//!
//! ```text
//! Mod 'Sodium Extra' (sodium-extra) 0.9.4 requires any version of sodium, which is missing!
//! ```
//!
//! 对看不懂英文的玩家，这一行里只有两个词是有用的（Sodium Extra、sodium），
//! 其余全是干扰。拆成「谁 / 要什么 / 要哪个版本 / 有没有」四件事再拼回中文，
//! 才答得上「我到底该装哪个」。

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// 一份日志尾部最多读多少字节。
///
/// 整合包的 latest.log 动辄十几兆，读全文纯属浪费；出问题的那几行一定在
/// 最末尾 —— 加载器是「先说结论、再自杀」的写法。
const TAIL_BYTES: u64 = 96 * 1024;

/// 一次最多列出几条依赖要求。
const MAX_REQUIREMENTS: usize = 6;

/// 认不出结构时，最多抄几行原文。
const MAX_LEFTOVERS: usize = 6;

/// 找崩溃报告时往前放宽多少秒。
///
/// 文件时间戳本身精度够，但系统时钟回拨、网络盘与 FAT 的时间粒度都可能让
/// 「刚写出来的文件」看起来比启动时刻还早一点。
const MTIME_SLACK: Duration = Duration::from_secs(5);

/// 启动失败的类型。分类只为了换个说法，不参与任何自动处置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// 缺前置：某个模组要求的东西不在盘上
    MissingDependency,
    /// 版本对不上：装了，但要求的是别的版本
    VersionMismatch,
    /// 同一个模组装了两份
    DuplicateMod,
    /// 加载器层面判定整组模组不兼容
    IncompatibleSet,
    /// 游戏崩了，但看不出和模组有关
    Crashed,
}

impl Kind {
    /// 弹窗第一行的标题。
    pub fn title(self) -> &'static str {
        match self {
            Kind::MissingDependency => "缺少模组前置",
            Kind::VersionMismatch => "模组版本对不上",
            Kind::DuplicateMod => "有模组装了两份",
            Kind::IncompatibleSet => "模组之间有冲突",
            Kind::Crashed => "游戏没能启动",
        }
    }

    /// 标题下面那句「该怎么办」。用祈使句，别写成说明文。
    pub fn hint(self) -> &'static str {
        match self {
            Kind::MissingDependency => {
                "把下面点名的模组装进这个实例的 mods 目录，注意装对版本。装完再启动一次。"
            }
            Kind::VersionMismatch => "下面写了要什么版本，按那个版本重新下一个，别用现在这份。",
            Kind::DuplicateMod => "同一个模组留一份就够：删掉旧的或新的一份，再启动一次。",
            Kind::IncompatibleSet => "按下面的提示卸掉或替换点名的那几个模组。",
            Kind::Crashed => "看崩溃报告里 Description 那一段，通常写着直接原因。",
        }
    }
}

/// 一条依赖要求：谁、要谁、要什么版本、盘上有没有。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Requirement {
    /// 提出要求的那个模组（显示名）
    pub requester: String,
    /// 它的 id（玩家能在 mods 文件名里认出来）
    pub requester_id: String,
    /// 它自己的版本
    pub requester_version: String,
    /// 它缺的那个前置的 id
    pub dep: String,
    /// 要的版本范围，已经译成人话（「任意版本」「版本 0.9.x」）
    pub want: String,
    pub state: DepState,
}

/// 前置的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DepState {
    /// 盘上根本没有
    Missing,
    /// 有，但版本不对
    Incompatible,
}

/// 从一段日志里认出来的东西。
#[derive(Debug, Clone)]
pub struct Found {
    pub kind: Kind,
    pub requirements: Vec<Requirement>,
    /// 认不出结构、但确实属于这段报错的原文行
    pub leftovers: Vec<String>,
}

/// 读出来的一次启动失败。
#[derive(Debug, Clone)]
pub struct Issue {
    pub kind: Kind,
    /// 整理好的中文说明，一行一条；`·` 开头的是明细行。
    pub details: Vec<String>,
    /// 这次启动新产生的崩溃报告（没有就是 `None`）。
    pub report: Option<PathBuf>,
    /// 这个实例的日志目录（弹窗上「打开日志目录」用）。
    pub log_dir: Option<PathBuf>,
    /// 这一次游戏的完整日志 `logs/latest.log`（弹窗上「崩溃日志」用）。
    ///
    /// 和 `log_dir` 分开存：目录只是「去哪儿找」，玩家真正要读的是那一份文件。
    /// 文件不存在时是 `None` —— 按钮跟着不出现，比按下去没反应好。
    pub log_file: Option<PathBuf>,
}

impl Issue {
    /// 一句话概括，写进启动器日志用。
    pub fn summary(&self) -> String {
        match self.details.first() {
            Some(first) => format!("{}：{}", self.kind.title(), first),
            None => self.kind.title().to_string(),
        }
    }
}

/// 认出来的标记：短语 → 归哪一类。
///
/// 这些只在**解析不出结构**时兜底用。顺序有讲究：越具体的排前面，
/// 先命中的给玩家更准的那句话。
const MARKERS: &[(&str, Kind)] = &[
    ("which is missing!", Kind::MissingDependency),
    ("Unmet dependency listing", Kind::MissingDependency),
    ("Missing or unsupported mandatory dependencies", Kind::MissingDependency),
    ("is missing, which is required by", Kind::MissingDependency),
    ("Duplicate mod", Kind::DuplicateMod),
    ("requires version", Kind::VersionMismatch),
    ("which is incompatible", Kind::VersionMismatch),
    ("Mod resolution encountered an incompatible mod set", Kind::IncompatibleSet),
    ("Incompatible mods found", Kind::IncompatibleSet),
    ("Mod resolution failed", Kind::IncompatibleSet),
];

/// 从一段日志里认出失败原因。
///
/// 认不出就返回 `None` —— 宁可什么都不说，也不要瞎猜一个原因给玩家看。
pub fn classify(text: &str) -> Option<Found> {
    let mut requirements: Vec<Requirement> = Vec::new();
    let mut duplicates: Vec<String> = Vec::new();
    let mut marker: Option<Kind> = None;

    for raw in text.lines() {
        // 清单项前面挂着 `- `，解析函数认的是「Mod '…'」开头，所以先剥。
        let line = strip_bullets(body(raw));
        if line.is_empty() {
            continue;
        }
        if let Some(req) = parse_fabric_requirement(line) {
            if requirements.len() < MAX_REQUIREMENTS && !requirements.iter().any(|have| have == &req) {
                requirements.push(req);
            }
            continue;
        }
        if let Some(req) = parse_forge_requirement(line) {
            if requirements.len() < MAX_REQUIREMENTS && !requirements.iter().any(|have| have == &req) {
                requirements.push(req);
            }
            continue;
        }
        if line.starts_with("Duplicate mod") {
            if duplicates.len() < MAX_LEFTOVERS {
                duplicates.push(line.to_string());
            }
            continue;
        }
        if marker.is_none()
            && let Some((_, kind)) = MARKERS.iter().find(|(m, _)| line.contains(m))
        {
            marker = Some(*kind);
        }
    }

    let kind = if !requirements.is_empty() {
        if requirements.iter().any(|r| r.state == DepState::Missing) {
            Kind::MissingDependency
        } else {
            Kind::VersionMismatch
        }
    } else if !duplicates.is_empty() {
        Kind::DuplicateMod
    } else {
        marker?
    };

    // 结构解析成功时不需要原文；解析不出才把「结论行之后那几行」抄下来。
    let leftovers = if requirements.is_empty() && duplicates.is_empty() {
        collect_leftovers(text)
    } else {
        Vec::new()
    };

    Some(Found {
        kind,
        requirements,
        leftovers: if duplicates.is_empty() {
            leftovers
        } else {
            duplicates.iter().map(|line| duplicate_line(line)).collect()
        },
    })
}

/// 认不出结构时，把结论行和它后面那几行抄下来。
fn collect_leftovers(text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let Some(index) = lines
        .iter()
        .position(|line| MARKERS.iter().any(|(m, _)| body(line).contains(m)))
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    push_unique(&mut out, tidy(lines[index]));
    for next in lines.iter().skip(index + 1) {
        if out.len() >= MAX_LEFTOVERS {
            break;
        }
        let trimmed = body(next);
        if trimmed.is_empty() {
            if out.len() > 1 {
                break;
            }
            continue;
        }
        if trimmed.starts_with('-') || trimmed.starts_with("Mod '") || trimmed.contains("Mod ID:") {
            push_unique(&mut out, tidy(next));
        } else if out.len() > 1 {
            break;
        }
    }
    out
}

fn push_unique(out: &mut Vec<String>, text: String) {
    if !text.is_empty() && !out.iter().any(|have| have == &text) {
        out.push(text);
    }
}

/// 解析 Fabric 的依赖要求句。
///
/// 形如 `Mod '<名字>' (<id>) <版本> requires <要什么>, which is <missing|incompatible>!`。
/// 名字里可能带单引号（`Reese's Sodium Options`），所以从右往左找 `' (`。
fn parse_fabric_requirement(line: &str) -> Option<Requirement> {
    let split = line.find(" requires ")?;
    let head = line[..split].strip_prefix("Mod '")?;
    let (name, rest) = head.rsplit_once("' (")?;
    let (id, after) = rest.split_once(')')?;
    let version = after.trim();

    let tail = &line[split + " requires ".len()..];
    let (predicate, state) = tail.rsplit_once(", which is ")?;
    let state = match state.trim().trim_end_matches('!') {
        "missing" => DepState::Missing,
        "incompatible" => DepState::Incompatible,
        _ => return None,
    };
    let (dep, want) = parse_predicate(predicate.trim())?;

    Some(Requirement {
        requester: name.trim().to_string(),
        requester_id: id.trim().to_string(),
        requester_version: version.to_string(),
        dep,
        want,
        state,
    })
}

/// `any version of sodium` / `version 0.9.x of sodium` / `any version of x between a and b`。
fn parse_predicate(text: &str) -> Option<(String, String)> {
    if let Some(rest) = text.strip_prefix("any version of ") {
        if let Some((dep, range)) = rest.rsplit_once(" between ") {
            let (low, high) = range.split_once(" and ")?;
            return Some((
                dep.trim().to_string(),
                format!("版本 {} 到 {}", low.trim(), high.trim()),
            ));
        }
        return Some((rest.trim().to_string(), "任意版本".to_string()));
    }
    if let Some(rest) = text.strip_prefix("version ") {
        let (range, dep) = rest.rsplit_once(" of ")?;
        let range = range.trim();
        if let Some(low) = range.strip_suffix(" or later") {
            return Some((
                dep.trim().to_string(),
                format!("版本 {} 或更高", low.trim()),
            ));
        }
        return Some((dep.trim().to_string(), humanize_range(range)));
    }
    None
}

/// 解析 Forge / NeoForge 的缺依赖清单。
///
/// 形如 `Mod ID: 'x', Requested by: 'y', Expected range: '[1.0,)', Actual version: 'MISSING'`。
fn parse_forge_requirement(line: &str) -> Option<Requirement> {
    let dep = quoted_after(line, "Mod ID: ")?;
    let requester = quoted_after(line, "Requested by: ").unwrap_or_default();
    let range = quoted_after(line, "Expected range: ").unwrap_or_default();
    let actual = quoted_after(line, "Actual version: ").unwrap_or_default();
    let missing = actual.is_empty()
        || actual.contains("MISSING")
        || actual.contains("FAILED")
        || actual.contains("null");
    Some(Requirement {
        requester: if requester.is_empty() {
            "某个模组".to_string()
        } else {
            requester.clone()
        },
        requester_id: requester,
        requester_version: String::new(),
        dep,
        want: if range.is_empty() {
            "任意版本".to_string()
        } else {
            humanize_range(&range)
        },
        state: if missing {
            DepState::Missing
        } else {
            DepState::Incompatible
        },
    })
}

/// 取 `key: 'value'` 里的 value。
fn quoted_after(line: &str, key: &str) -> Option<String> {
    let start = line.find(key)? + key.len();
    let rest = &line[start..];
    let open = rest.find('\'')?;
    let rest = &rest[open + 1..];
    let close = rest.find('\'')?;
    Some(rest[..close].to_string())
}

/// 把版本范围译成人话。
///
/// 加载器有两种写法：Maven 区间（`[1.0,)`、`(1.0,2.0)`）和比较符（`>=1.0 <2.0`、`~0.9`）。
/// 原样摆给玩家看不懂，所以逐种翻一遍；认不出的保持原样，不要瞎编。
pub fn humanize_range(raw: &str) -> String {
    let text = raw.trim();
    if text.is_empty() {
        return "任意版本".to_string();
    }
    if text.len() >= 2
        && (text.starts_with('[') || text.starts_with('('))
        && (text.ends_with(']') || text.ends_with(')'))
    {
        let low_inclusive = text.starts_with('[');
        let high_inclusive = text.ends_with(']');
        let inner = &text[1..text.len() - 1];
        let (low, high) = inner.split_once(',').unwrap_or((inner, ""));
        let low = low.trim();
        let high = high.trim();
        if low.is_empty() && high.is_empty() {
            return "任意版本".to_string();
        }
        if high.is_empty() {
            return if low_inclusive {
                format!("版本 {} 或更高", low)
            } else {
                format!("版本高于 {}", low)
            };
        }
        if low.is_empty() {
            return if high_inclusive {
                format!("版本 {} 或更低", high)
            } else {
                format!("版本低于 {}", high)
            };
        }
        return format!(
            "版本 {} 到 {}{}",
            low,
            high,
            if high_inclusive { "" } else { "（不含）" }
        );
    }
    if let Some(rest) = text.strip_prefix(">=") {
        if let Some((low, high)) = rest.split_once('<') {
            let low = low.trim();
            let high = high.trim();
            return format!("版本 {} 到 {}（不含）", low, high);
        }
        return format!("版本 {} 或更高", rest.trim());
    }
    if let Some(rest) = text.strip_prefix(">") {
        return format!("版本高于 {}", rest.trim());
    }
    if let Some(rest) = text.strip_prefix("<=") {
        return format!("版本 {} 或更低", rest.trim());
    }
    if let Some(rest) = text.strip_prefix('<') {
        return format!("版本低于 {}", rest.trim());
    }
    if let Some(rest) = text.strip_prefix('~') {
        return format!("版本 {} 系列", rest.trim());
    }
    if let Some(rest) = text.strip_prefix('^') {
        return format!("版本 {} 及以上的兼容版本", rest.trim());
    }
    format!("版本 {}", text)
}

/// 把结构化结果写成中文。
///
/// 同一个前置被好几个模组要的情况很常见（Sodium 一挂，Sodium Extra 和
/// Reese's Sodium Options 一起报）。先按前置归组，玩家一眼就知道**装哪一个**
/// 能让下面这一整片消失。
pub fn describe(found: &Found) -> Vec<String> {
    let mut lines = Vec::new();

    // 保持首次出现的顺序：加载器的清单本来就是按模组排的，改顺序会显得跳。
    let mut groups: Vec<(String, DepState)> = Vec::new();
    for req in &found.requirements {
        if !groups.iter().any(|(dep, state)| dep == &req.dep && *state == req.state) {
            groups.push((req.dep.clone(), req.state));
        }
    }

    for (dep, state) in &groups {
        let members: Vec<&Requirement> = found
            .requirements
            .iter()
            .filter(|req| &req.dep == dep && req.state == *state)
            .collect();
        let mut head = match state {
            DepState::Missing => format!("缺前置「{}」", dep),
            DepState::Incompatible => format!("前置「{}」的版本对不上", dep),
        };
        if members.len() > 1 {
            head.push_str(&format!("，{} 个模组都在等它", members.len()));
        }
        lines.push(head);
        for req in members {
            lines.push(format!("· {}", requester_line(req)));
        }
    }

    lines
}

/// 一行说明：谁、要什么。
fn requester_line(req: &Requirement) -> String {
    let mut text = format!("「{}」", req.requester);
    if !req.requester_id.is_empty() {
        text.push_str(&format!("（{}", req.requester_id));
        if !req.requester_version.is_empty() {
            text.push_str(&format!(" {}", req.requester_version));
        }
        text.push('）');
    } else if !req.requester_version.is_empty() {
        text.push_str(&format!(" {}", req.requester_version));
    }
    // `want` 已经带了「版本」两个字（Forge 那边单独显示时要它），
    // 拼进句子时去掉，免得读成「需要版本版本 0.9.x」。
    if req.want == "任意版本" {
        text.push_str(" · 不限版本");
    } else {
        let want = req.want.strip_prefix("版本 ").unwrap_or(&req.want);
        text.push_str(&format!(" · 需要 {}", want));
    }
    match req.state {
        DepState::Missing => text.push_str(" · mods 里没有它"),
        DepState::Incompatible => text.push_str(" · 装的那份不符合"),
    }
    text
}

/// 重复模组那一句：尽量只留文件名，别把整条路径糊到玩家脸上。
fn duplicate_line(line: &str) -> String {
    let jars: Vec<String> = line
        .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .filter(|token| token.ends_with(".jar"))
        .map(|token| {
            token
                .rsplit(['\\', '/'])
                .next()
                .unwrap_or(token)
                .to_string()
        })
        .collect();
    if jars.len() >= 2 {
        format!("同一个模组在 mods 里有两份：{} —— 留一份就够。", jars.join("、"))
    } else {
        format!("同一个模组装了两份：{}", tidy(line))
    }
}

/// 把日志行收拾成能给玩家看的样子：去掉行首的时间戳、`[Render thread/WARN]`
/// 这类前缀、以及加载器清单前面的项目符号。
pub fn tidy(line: &str) -> String {
    let mut text = body(line);
    while text.starts_with('-') {
        text = text[1..].trim();
    }
    text.to_string()
}

/// 剥掉行首的项目符号（`- ` / `* `），解析依赖句之前用。
fn strip_bullets(line: &str) -> &str {
    let mut text = line.trim();
    while text.starts_with('-') || text.starts_with('*') {
        text = text[1..].trim();
    }
    text
}

/// 去掉行首的 `[22:05:54] [Render thread/ERROR]: ` 这一段。
///
/// 保留项目符号 —— 判断「这行是不是清单项」靠的正是它。
fn body(line: &str) -> &str {
    let text = line.trim();
    if text.starts_with('[')
        && let Some(pos) = text.find("]: ")
    {
        return text[pos + 3..].trim();
    }
    text
}

/// 崩溃报告里的两行关键信息：`Description:` 与第一条异常。
pub fn crash_headline(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Description:") {
            out.push(format!("崩溃报告里写的直接原因：{}", rest.trim()));
        }
    }
    if let Some(line) = text
        .lines()
        .map(str::trim)
        .find(|l| l.contains("Exception:") || l.contains("Error:"))
    {
        out.push(format!("第一条异常：{}", line));
    }
    out.truncate(2);
    out
}

/// 读文件末尾的一段。文件不存在、读不动都返回空串：诊断失败不该盖过
/// 「游戏确实没能启动」这件事本身。
pub fn read_tail(path: &Path) -> String {
    let Ok(mut file) = std::fs::File::open(path) else {
        return String::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(TAIL_BYTES);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut buf = Vec::with_capacity(TAIL_BYTES as usize);
    if file.take(TAIL_BYTES).read_to_end(&mut buf).is_err() {
        return String::new();
    }
    // 从中间切开可能把一个多字节字符劈成两半，`lossy` 会把它换成占位符。
    String::from_utf8_lossy(&buf).into_owned()
}

/// 这个实例目录下最新的一份崩溃报告。
pub fn newest_crash_report(run_dir: &Path) -> Option<PathBuf> {
    let dir = run_dir.join("crash-reports");
    let entries = std::fs::read_dir(&dir).ok()?;
    entries
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .map(|name| name.starts_with("crash-") && name.ends_with(".txt"))
                .unwrap_or(false)
        })
        .filter_map(|entry| {
            let path = entry.path();
            let stamp = entry.metadata().ok()?.modified().ok()?;
            Some((stamp, path))
        })
        .max_by_key(|(stamp, _)| *stamp)
        .map(|(_, path)| path)
}

/// 读一次启动失败的现场。
///
/// `run_dir` 是游戏真正的工作目录（隔离实例是 `versions/<id>/`）；
/// `extra` 是额外的候选日志（启动器自己接住的输出之类）；
/// `since` 是这次启动开始的时刻，早于它的崩溃报告一律算上一局留下的。
///
/// 什么都读不出来就返回 `None`：界面据此保持安静，而不是弹一个「未知错误」。
pub fn diagnose(run_dir: &Path, extra: &[PathBuf], since: Option<SystemTime>) -> Option<Issue> {
    let log_dir = run_dir.join("logs");
    // 完整日志未必存在（进程还没走到写日志就退掉的情况有），存在才给按钮。
    let latest = log_dir.join("latest.log");
    let log_file = latest.is_file().then_some(latest);
    let report = since.and_then(|since| {
        let cutoff = since.checked_sub(MTIME_SLACK).unwrap_or(since);
        newest_crash_report(run_dir).filter(|path| {
            std::fs::metadata(path)
                .and_then(|m| m.modified())
                .map(|stamp| stamp >= cutoff)
                .unwrap_or(false)
        })
    });

    // 先看加载器拒绝启动时会写的地方：原因只在那里。
    let mut sources: Vec<PathBuf> = extra.to_vec();
    sources.push(log_dir.join("latest.log"));

    for source in &sources {
        let text = read_tail(source);
        if let Some(found) = classify(&text) {
            let mut details = describe(&found);
            details.extend(found.leftovers);
            return Some(Issue {
                kind: found.kind,
                details,
                report,
                log_dir: Some(log_dir),
                log_file,
            });
        }
    }

    // 没认出模组相关的标记，但有新崩溃报告：先把崩溃描述交出去。
    if let Some(report) = report {
        let text = read_tail(&report);
        let details = crash_headline(&text);
        return Some(Issue {
            kind: Kind::Crashed,
            details: if details.is_empty() {
                vec![format!("崩溃报告：{}", report.display())]
            } else {
                details
            },
            report: Some(report),
            log_dir: Some(log_dir),
            log_file,
        });
    }

    // 连崩溃报告都没有，但 latest.log 里有报错行：至少说明白了最后一句。
    let text = read_tail(&log_dir.join("latest.log"));
    let last_error = text
        .lines()
        .rev()
        .find(|line| line.contains("/ERROR]") || line.contains("/FATAL]"))
        .map(tidy)
        .filter(|line| !line.is_empty());
    last_error.map(|line| Issue {
        kind: Kind::Crashed,
        details: vec![line],
        report: None,
        log_dir: Some(log_dir),
        log_file,
    })
}
#[cfg(test)]
mod tests {
    use super::*;

    /// Fabric 拒绝启动时的真实写法：先一句结论，再一段带 `-` 的清单。
    const FABRIC_MISSING: &str = concat!(
        "[22:05:55] [main/INFO]: Loading Minecraft 26.3 with Fabric Loader 0.19.5\n",
        "[22:05:56] [main/ERROR]: Incompatible mods found!\n",
        "[22:05:56] [main/ERROR]: \tnet.fabricmc.loader.impl.FormattedException: Some of your mods are incompatible with the game or each other!\n",
        "[22:05:56] [main/ERROR]: Unmet dependency listing:\n",
        "[22:05:56] [main/ERROR]: \t - Mod 'Sodium Extra' (sodium-extra) 0.9.4 requires any version of sodium, which is missing!\n",
        "[22:05:56] [main/ERROR]: \t - Mod 'Reese's Sodium Options' (reeses-sodium-options) 2.2.5 requires version 0.9.x of sodium, which is missing!\n",
        "[22:05:56] [main/ERROR]: \tat net.fabricmc.loader.impl.launch.knot.Knot.init(Knot.java:142)\n",
    );

    #[test]
    fn the_requirement_is_split_into_who_wants_what() {
        let found = classify(FABRIC_MISSING).expect("该认出缺前置");
        assert_eq!(found.kind, Kind::MissingDependency);
        assert_eq!(found.requirements.len(), 2, "{:?}", found.requirements);

        let first = &found.requirements[0];
        assert_eq!(first.requester, "Sodium Extra");
        assert_eq!(first.requester_id, "sodium-extra");
        assert_eq!(first.requester_version, "0.9.4");
        assert_eq!(first.dep, "sodium");
        assert_eq!(first.want, "任意版本");
        assert_eq!(first.state, DepState::Missing);
    }

    #[test]
    fn a_name_with_an_apostrophe_still_parses() {
        // `Reese's Sodium Options` 中间那个单引号曾经会把「名字」和「id」切错。
        let found = classify(FABRIC_MISSING).expect("该认出来");
        let second = found
            .requirements
            .iter()
            .find(|r| r.requester_id == "reeses-sodium-options")
            .expect("应认出第二个模组");
        assert_eq!(second.requester, "Reese's Sodium Options");
        assert_eq!(second.want, "版本 0.9.x");
    }

    #[test]
    fn requirements_on_one_dependency_are_grouped_under_it() {
        // 两个模组都在等 sodium —— 玩家只需要装一次，界面上得看得出一件事。
        let found = classify(FABRIC_MISSING).unwrap();
        let lines = describe(&found);
        assert!(
            lines[0].starts_with("缺前置「sodium」") && lines[0].contains("2 个模组"),
            "{lines:?}"
        );
        // 明细行以「·」开头，写着谁在等、要什么版本、现在什么状况。
        assert!(lines[1].starts_with('·') && lines[1].contains("Sodium Extra"), "{lines:?}");
        assert!(lines[1].contains("不限版本"), "{lines:?}");
        assert!(lines[1].contains("mods 里没有它"), "{lines:?}");
        // 不给玩家看英文原话。
        assert!(
            lines.iter().all(|l| !l.contains("which is missing") && !l.contains("requires")),
            "{lines:?}"
        );
    }

    #[test]
    fn a_version_range_becomes_words() {
        assert_eq!(humanize_range("[1.0,)"), "版本 1.0 或更高");
        assert_eq!(humanize_range("(,2.0]"), "版本 2.0 或更低");
        assert_eq!(humanize_range("[1.0,2.0)"), "版本 1.0 到 2.0（不含）");
        assert_eq!(humanize_range(">=1.0 <2.0"), "版本 1.0 到 2.0（不含）");
        assert_eq!(humanize_range("~0.9"), "版本 0.9 系列");
        assert_eq!(humanize_range(""), "任意版本");
        // 认不出的保持原样，别瞎编一个范围。
        assert_eq!(humanize_range("0.9.x"), "版本 0.9.x");
    }

    #[test]
    fn an_installed_but_wrong_version_is_not_called_missing() {
        let text = concat!(
            "[main/ERROR]: Mod 'Create' (create) 0.5.1 requires version 0.6.x of flywheel, ",
            "which is incompatible!\n",
        );
        let found = classify(text).expect("该认出来");
        assert_eq!(found.kind, Kind::VersionMismatch);
        assert_eq!(found.requirements[0].dep, "flywheel");
        assert_eq!(found.requirements[0].want, "版本 0.6.x");
        let lines = describe(&found);
        assert!(lines[0].contains("版本对不上"), "{lines:?}");
        assert!(lines[1].contains("装的那份不符合"), "{lines:?}");
    }

    #[test]
    fn a_forge_style_listing_is_understood() {
        let text = concat!(
            "[main/ERROR]: Missing or unsupported mandatory dependencies:\n",
            "[main/ERROR]: \tMod ID: 'flywheel', Requested by: 'create', Expected range: '[0.6.0,)', Actual version: 'MISSING'\n",
        );
        let found = classify(text).expect("该认出来");
        assert_eq!(found.kind, Kind::MissingDependency);
        let req = &found.requirements[0];
        assert_eq!(req.dep, "flywheel");
        assert_eq!(req.requester, "create");
        assert_eq!(req.want, "版本 0.6.0 或更高");
    }

    #[test]
    fn two_copies_of_one_mod_name_the_jar_files() {
        let text = "[main/ERROR]: Duplicate mod: carpet-extra (carpet-extra) at mods/carpet-extra-1.4.jar and mods/carpet-extra-1.5.jar\n";
        let found = classify(text).expect("该认出来");
        assert_eq!(found.kind, Kind::DuplicateMod);
        assert!(
            found.leftovers[0].contains("carpet-extra-1.4.jar")
                && found.leftovers[0].contains("carpet-extra-1.5.jar"),
            "{:?}",
            found.leftovers
        );
    }

    #[test]
    fn an_unknown_marker_falls_back_to_the_raw_lines() {
        // 认不出结构时不能装作认识：原样交出去，总比编一个原因好。
        let text = concat!(
            "[main/ERROR]: Mod resolution encountered an incompatible mod set!\n",
            "[main/ERROR]: \t- Some odd loader sentence\n",
        );
        let found = classify(text).expect("该认出冲突");
        assert_eq!(found.kind, Kind::IncompatibleSet);
        assert!(found.requirements.is_empty());
        assert!(
            found.leftovers.iter().any(|l| l.contains("incompatible mod set")),
            "{:?}",
            found.leftovers
        );
    }

    #[test]
    fn a_healthy_log_is_left_alone() {
        let text = concat!(
            "[main/INFO]: Loading Minecraft 26.3 with Fabric Loader 0.19.5\n",
            "[main/INFO]: Loading 144 mods:\n",
            "[Render thread/INFO]: Setting user: Steve\n",
            "[Render thread/INFO]: Backend library: LWJGL version 3.4.3-snapshot\n",
        );
        assert!(classify(text).is_none(), "正常日志不该被诊断成故障");
    }

    #[test]
    fn diagnose_reads_the_instance_log() {
        let dir = crate::testutil::fresh_dir("modissue-log");
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        std::fs::write(dir.join("logs").join("latest.log"), FABRIC_MISSING).unwrap();

        let issue = diagnose(&dir, &[], Some(SystemTime::now())).expect("该读出一份说明");
        assert_eq!(issue.kind, Kind::MissingDependency);
        assert_eq!(issue.log_dir.as_deref(), Some(dir.join("logs").as_path()));
        assert!(issue.report.is_none(), "没有崩溃报告就不该编一个出来");
        assert!(issue.summary().contains("sodium"), "{}", issue.summary());
    }

    #[test]
    fn the_crash_log_button_only_shows_up_when_the_file_is_there() {
        // 「崩溃日志」按下去要打开具体某个文件，不是某个目录。
        // 文件不存在时它必须是 None —— 否则按钮亮着、按下去什么都不发生。
        let dir = crate::testutil::fresh_dir("modissue-logfile");
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        std::fs::write(dir.join("logs").join("latest.log"), FABRIC_MISSING).unwrap();

        let issue = diagnose(&dir, &[], Some(SystemTime::now())).expect("该读出一份说明");
        assert_eq!(
            issue.log_file.as_deref(),
            Some(dir.join("logs").join("latest.log").as_path()),
            "有 latest.log 就该给出这一份文件"
        );

        // 只有崩溃报告、没有 latest.log 的那种情况。
        let bare = crate::testutil::fresh_dir("modissue-nologfile");
        std::fs::create_dir_all(bare.join("crash-reports")).unwrap();
        std::fs::write(
            bare.join("crash-reports").join("crash-2026-11-30_22.05.54-client.txt"),
            "Description: Rendering overlay\n",
        )
        .unwrap();
        let issue = diagnose(&bare, &[], Some(SystemTime::now())).expect("崩溃报告也能说明问题");
        assert!(issue.log_file.is_none(), "没有 latest.log 就别给按钮");
    }

    #[test]
    fn a_silent_instance_says_nothing() {
        let dir = crate::testutil::fresh_dir("modissue-quiet");
        assert!(diagnose(&dir, &[], Some(SystemTime::now())).is_none());
    }

    #[test]
    fn a_crash_report_is_read_for_its_description() {
        let dir = crate::testutil::fresh_dir("modissue-crash");
        let now = SystemTime::now();
        std::fs::create_dir_all(dir.join("crash-reports")).unwrap();
        std::fs::write(
            dir.join("crash-reports").join("crash-2026-11-30_22.05.54-client.txt"),
            concat!(
                "---- Minecraft Crash Report ----\n",
                "// My bad.\n\n",
                "Description: Rendering overlay\n\n",
                "java.lang.NullPointerException: Cannot invoke something\n",
            ),
        )
        .unwrap();

        let issue = diagnose(&dir, &[], Some(now)).expect("该读出一份说明");
        assert_eq!(issue.kind, Kind::Crashed);
        assert!(
            issue.details.iter().any(|d| d.contains("Rendering overlay")),
            "{:?}",
            issue.details
        );
        assert!(issue.report.is_some());
    }
}