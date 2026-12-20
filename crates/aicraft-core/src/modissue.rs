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
    /// 版本不匹配：装了，但要求的是别的版本
    VersionMismatch,
    /// 同一模组重复安装了两份
    DuplicateMod,
    /// 加载器层面判定整组模组不兼容
    IncompatibleSet,
    /// 游戏崩了，但看不出和模组有关
    Crashed,
    /// 进程退掉了，日志里一个字都没留下
    Unexplained,
}

impl Kind {
    /// 弹窗第一行的标题。
    pub fn title(self) -> &'static str {
        match self {
            Kind::MissingDependency => "缺少模组前置",
            Kind::VersionMismatch => "模组版本不匹配",
            Kind::DuplicateMod => "存在重复安装的模组",
            Kind::IncompatibleSet => "模组之间存在冲突",
            // 这个词两种时刻都得站得住：开不出来是它，玩到一半炸了也是它。
            // 原先写「游戏没能启动」，可看门狗拉回来的那一趟里，游戏明明
            // 已经跑了几十分钟才炸 —— 那时候说「没能启动」是在撒谎。
            Kind::Crashed => "游戏已崩溃",
            Kind::Unexplained => "游戏异常退出",
        }
    }

    /// 标题下面那句「该怎么办」。用祈使句，别写成说明文。
    pub fn hint(self) -> &'static str {
        match self {
            Kind::MissingDependency => {
                "请将下列模组安装至本实例的 mods 目录，并确认版本相符，随后重新启动。"
            }
            Kind::VersionMismatch => "请按下列要求的版本重新获取该模组，勿沿用当前这一份。",
            Kind::DuplicateMod => "同一模组仅需保留一份：删除旧的一份后再启动。",
            Kind::IncompatibleSet => "请按下列提示卸载或替换被指明的模组。",
            Kind::Crashed => "请查看崩溃报告中 Description 一段，直接原因通常记录在此。",
            Kind::Unexplained => {
                "日志中未记录原因。请查看「崩溃日志」末尾数十行，其中为退出前最后的输出。"
            }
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
    /// 从日志里自动认出来的毛病，一句话。
    ///
    /// 和 `kind` 不是一回事：`kind` 说的是「失败的大类」（缺前置、崩了…），
    /// 这里说的是「具体是哪一种崩法」—— 内存爆了、Java 版本低了、两个模组
    /// 抢着改同一处代码。认不出来就是 `None`，弹窗少一行，不瞎猜。
    pub diagnosis: Option<String>,
    /// 这一次具体能试什么。空表示只有 `kind.hint()` 那句通用的话。
    ///
    /// 认得出毛病时是**针对这一种**的办法，认不出才退回按类分的通用建议 ——
    /// 玩家要的是「现在该动哪个」，不是「这一类问题一般怎么回事」。
    pub advice: Vec<String>,
    /// 报告里点名的「就是它」：模组 id，或者被 tick 的实体 / 方块。
    ///
    /// 这是玩家真正需要的那一个词 —— 没有它，「有模组注入失败」等于什么都没说。
    pub blamed: Option<String>,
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
            DepState::Missing => format!("缺少前置「{}」", dep),
            DepState::Incompatible => format!("前置「{}」版本不符", dep),
        };
        if members.len() > 1 {
            head.push_str(&format!("，另有 {} 个模组均依赖此模组", members.len()));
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
        DepState::Missing => text.push_str(" · mods 目录中未找到"),
        DepState::Incompatible => text.push_str(" · 已安装的版本不符"),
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
        format!("同一模组在 mods 目录中存在两份：{}，保留其一即可。", jars.join("、"))
    } else {
        format!("同一模组重复安装：{}", tidy(line))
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

/// 崩溃报告里 `Description:` 那一行。
///
/// 报告一开头就写着「崩的时候在干什么」（`Rendering overlay`、`Ticking entity`），
/// 这是整份文件里唯一一句作者写给人看的话。后面那一大段异常名不给玩家看 ——
/// 那是给 ["crashsign"] 认字用的，认得出来就换成中文结论，认不出来也不必摆原话。
pub fn crash_headline(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter_map(|line| line.strip_prefix("Description:"))
        .map(|rest| format!("崩溃报告中记录的场景：{}", rest.trim()))
        .filter(|line| !line.ends_with('：'))
        .take(1)
        .collect()
}

/// 认一遍这段日志，把「具体是什么毛病」和「这次能试什么」一并交回去。
///
/// 认不出就只剩按类分的通用建议 —— 那也算话，只是没那么准。`kind` 传进来是
/// 为了在认不出时挑对那一套通用建议（缺前置的通用建议和内存溢出的差得远）。
fn advice_from(kind: Kind, text: &str) -> (Option<String>, Vec<String>, Option<String>) {
    match crate::crashsign::read(text) {
        Some(reading) => (Some(reading.what), reading.advice, reading.blamed),
        None => (None, advice_for(kind), None),
    }
}

/// 这一类的失败还能试什么。
///
/// 和 `Kind::hint()` 分开：hint 是「按下面写的做」那一句，这里写的是
/// 「按那个做也没好，下一步试什么」—— 玩家真正卡住的地方在后面。
pub fn advice_for(kind: Kind) -> Vec<String> {
    let lines: &[&str] = match kind {
        Kind::MissingDependency => &[
            "请在 Modrinth 或 CurseForge 检索下列模组编号，获取与本实例游戏版本、加载器均相符的版本。",
            "前置未装齐时，加载器的报错会逐条减少；请安装后重新启动，确认剩余条目。",
        ],
        Kind::VersionMismatch => &[
            "请将现有文件移出 mods 目录，替换为下列指定版本，避免两份并存。",
            "模组版本应与游戏版本对应：更换游戏版本后，模组需整批重新选取。",
        ],
        Kind::DuplicateMod => &[
            "mods 目录中同一模组只保留一份：可依据 jar 文件名中的模组名删除重复项。",
            "整合包自带与手动安装各存一份的情况较为常见，也最易被忽略。",
        ],
        Kind::IncompatibleSet => &[
            "请按下列提示先卸载其中一项再启动，若能通过即可确认冲突来源。",
            "常见情形为同类功能安装了两份（两个小地图、两个优化核心），彼此拒绝加载。",
        ],
        Kind::Crashed => &[
            "请先查看崩溃报告中的 Description 一行：显卡驱动、内存不足、模组注入失败均记录于此。",
            "若近期调整过模组，请将这一批全部撤下；能够启动即可确认问题在其中一份。",
        ],
        Kind::Unexplained => &[
            "请查看「崩溃日志」末尾数十行，其中为游戏退出前的最后输出。",
            "若完全无输出，多属 JVM 层面问题：Java 版本不符、内存分配过低，或被安全软件拦截。",
        ],
    };
    lines.iter().map(|line| line.to_string()).collect()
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

/// 启动器替游戏接住的那一份控制台输出落在哪儿。
///
/// 启动器是 GUI 子系统，没有控制台可写；拉起 `javaw` 时不把 stdout/stderr
/// 重定向掉，游戏在窗口出现前说的话就随进程一起消失了 —— 而加载器拒绝启动时
/// 说的正是那几句话。路径固定，[`diagnose`] 自己会来读，调用方不必记住。
pub fn capture_path(run_dir: &Path) -> PathBuf {
    run_dir.join("logs").join("launcher-capture.log")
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
    //
    // 顺序有讲究：`latest.log` 排在接住的输出前面。两份都有内容时，游戏自己
    // 写的那份是 UTF-8，而接住的那份走的是 JVM 的控制台编码（这台机器上是
    // GBK），中文抄进弹窗会变成乱码。只有 `latest.log` 读不出东西时才轮到它。
    let mut sources: Vec<PathBuf> = extra.to_vec();
    sources.push(log_dir.join("latest.log"));
    let capture = capture_path(run_dir);
    if !sources.contains(&capture) {
        sources.push(capture);
    }

    for source in &sources {
        let text = read_tail(source);
        if let Some(found) = classify(&text) {
            let mut details = describe(&found);
            details.extend(found.leftovers);
            let (diagnosis, advice, blamed) = advice_from(found.kind, &text);
            return Some(Issue {
                kind: found.kind,
                details,
                report,
                log_dir: Some(log_dir),
                log_file,
                diagnosis,
                advice,
                blamed,
            });
        }
    }

    // 没认出模组相关的标记，但有新崩溃报告：先把崩溃描述交出去。
    if let Some(report) = report {
        let text = read_tail(&report);
        let details = crash_headline(&text);
        let (diagnosis, advice, blamed) = advice_from(Kind::Crashed, &text);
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
            diagnosis,
            advice,
            blamed,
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
    last_error.map(|line| {
        let (diagnosis, advice, blamed) = advice_from(Kind::Crashed, &text);
        // 认得出毛病时就不要那行英文了 —— 结论已经把它说清楚了，
        // 摆着原话只是让弹窗更难读。认不出才留着：那是唯一的信息。
        let details = if diagnosis.is_some() {
            Vec::new()
        } else {
            vec![line]
        };
        Issue {
            kind: Kind::Crashed,
            details,
            report: None,
            log_dir: Some(log_dir),
            log_file,
            diagnosis,
            advice,
            blamed,
        }
    })
}

/// 记在盘上的「这一局还没人看结果」。
///
/// 默认设置是「关掉启动器、游戏结束后再把自己拉回来」：启动器在窗口出现时
/// 就已经退出，之后游戏崩不崩、退得干不干净，**没有进程在场**。等它被
/// 拉回来的时候，启动器只知道「上回有一局」，不知道那一局是怎么结束的。
///
/// 所以退出前把现场写下来：游戏目录 + 这一局的开始时刻。看门狗等游戏真的
/// 消失之后再把启动器拉起来（带上 `--after-game`），启动器一睁眼就去读这份
/// 记录，按它把那一局的结局读一遍。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    /// 这一局真正的工作目录（隔离实例是 `versions/<id>/`）。
    pub run_dir: PathBuf,
    /// 这一局开始的时刻（Unix 毫秒）。早于它的崩溃报告算上一局留下的。
    pub started_ms: u64,
}

/// 记录文件的头一行。改它等于让旧记录失效 —— 旧记录本来就该失效。
const PENDING_MAGIC: &str = "aicraft-pending-crash 1";

/// 记录文件放哪儿：数据目录根下，和日志目录并排。
fn pending_path() -> PathBuf {
    crate::settings::data_dir().join("pending-crash.txt")
}

/// 退出前把这一局记下来。写不进去只是少了一条线索，不该拦住启动流程。
pub fn arm_pending(run_dir: &Path, since: SystemTime) -> bool {
    let started_ms = since
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let path = pending_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let text = format!("{}\n{}\n{}\n", PENDING_MAGIC, started_ms, run_dir.display());
    std::fs::write(&path, text).is_ok()
}

/// 读走上一次的记录（读到就删：同一局不该被读第二遍）。
///
/// 读不出来、格式不认识、路径不存在，一律当没有 —— 界面上多一张凭空出现的
/// 「崩溃了」比少一张更糟。
pub fn take_pending() -> Option<Pending> {
    let path = pending_path();
    let text = std::fs::read_to_string(&path).ok();
    // 不管读成没读成，这条记录都到此为止。
    let _ = std::fs::remove_file(&path);
    let text = text?;
    let mut lines = text.lines();
    if lines.next()? != PENDING_MAGIC {
        return None;
    }
    let started_ms: u64 = lines.next()?.trim().parse().ok()?;
    let run_dir = PathBuf::from(lines.next()?.trim());
    if !run_dir.is_dir() {
        return None;
    }
    Some(Pending { run_dir, started_ms })
}

/// 一张纸条最多算数多久。
///
/// 看门狗是「游戏一结束就立刻把启动器拉回来」的，两者前后差几秒。留一天，
/// 是为了容忍机器休眠、玩家顺手关掉又隔天开机这类正常情形；再久就不算数了 ——
/// 一张两天前的纸条配上两天前的日志，报出来的早已不是「刚才那一局」。
const PENDING_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

impl Pending {
    /// 把记录里的毫秒数还原成时刻。
    pub fn started_at(&self) -> SystemTime {
        std::time::UNIX_EPOCH + Duration::from_millis(self.started_ms)
    }

    /// 这张纸条是不是还算数。
    ///
    /// 过期的不报：隔着好几天去解释「上一局为什么崩」，说的多半是玩家
    /// 早就翻过篇的事，而弹窗本身是有代价的。
    pub fn is_fresh(&self) -> bool {
        match SystemTime::now().duration_since(self.started_at()) {
            Ok(age) => age <= PENDING_MAX_AGE,
            // 时间戳落在未来（改过系统时间）就当新的，别拿它当过期丢掉。
            Err(_) => true,
        }
    }
}

/// 这一局是自己关掉的吗？
///
/// 游戏正常退出时，最后总会落一句 `Stopping!`（Minecraft 自己关停时写的）；
/// 崩溃、被杀、被系统掐掉的都走不到那一行。判断只用它 —— 比看退出码可靠：
/// 崩溃和「玩家点了退出」在退出码上未必分得开，而且我们连退出码都拿不到。
pub fn exited_cleanly(run_dir: &Path) -> bool {
    let text = read_tail(&run_dir.join("logs").join("latest.log"));
    text.lines().any(|line| line.contains("Stopping!"))
}

/// 上一局的结局：该说点什么就给一份 `Issue`，正常退出就 `None`。
///
/// 正常退出**必须**安静：默认设置是「关掉启动器、游戏结束后拉回来」，
/// 每一局玩完都会被拉回来一次。要是那一下也弹个「游戏异常退出」，
/// 玩家每关一次游戏就挨一记误报。
pub fn verdict(run_dir: &Path, started: SystemTime) -> Option<Issue> {
    if exited_cleanly(run_dir) {
        return None;
    }
    Some(diagnose(run_dir, &[], Some(started)).unwrap_or_else(|| unexplained(run_dir)))
}

/// 进程退掉了，日志里却没有一句话说为什么。
///
/// 这条和 `diagnose` 是**两种不同**的沉默：`diagnose` 读不出东西就不说话，
/// 界面安安静静；而这里是「退出码确实不是 0，可盘上什么原因都没留下」——
/// 玩家看到的是游戏一闪而过，同样需要一个说法，哪怕这个说法是「没找到原因」。
///
/// 仍然带上日志与报告的位置：下一步就是让人自己去看最后那几行。
pub fn unexplained(run_dir: &Path) -> Issue {
    let log_dir = run_dir.join("logs");
    let latest = log_dir.join("latest.log");
    let log_file = latest.is_file().then_some(latest);
    let report = newest_crash_report(run_dir);
    Issue {
        kind: Kind::Unexplained,
        details: vec![
            "游戏进程已退出，但日志中未记录可定位的报错信息。".to_string(),
        ],
        report,
        log_dir: Some(log_dir),
        log_file,
        diagnosis: None,
        advice: advice_for(Kind::Unexplained),
        blamed: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 启动器接住的 stderr 也算线索：进程没活到写 latest.log 就退掉时，
    /// 加载器那几句拒绝启动的话只留在这里。
    #[test]
    fn the_capture_file_is_read_even_without_a_latest_log() {
        let dir = crate::testutil::fresh_dir("modissue-capture");
        let logs = dir.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(capture_path(&dir), FABRIC_MISSING).unwrap();

        let issue = diagnose(&dir, &[], None).expect("接住的输出也要读");
        assert_eq!(issue.kind, Kind::MissingDependency);
        assert!(issue.log_file.is_none(), "没有 latest.log 就不该给这个按钮");
    }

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
            lines[0].starts_with("缺少前置「sodium」") && lines[0].contains("2 个模组"),
            "{lines:?}"
        );
        // 明细行以「·」开头，写着谁在等、要什么版本、现在什么状况。
        assert!(lines[1].starts_with('·') && lines[1].contains("Sodium Extra"), "{lines:?}");
        assert!(lines[1].contains("不限版本"), "{lines:?}");
        assert!(lines[1].contains("mods 目录中未找到"), "{lines:?}");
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
        assert!(lines[0].contains("版本不符"), "{lines:?}");
        assert!(lines[1].contains("已安装的版本不符"), "{lines:?}");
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

    #[test]
    fn an_out_of_memory_crash_is_answered_with_memory_advice() {
        // 玩家要的不是「原话」，是「那我该动哪儿」。
        let dir = crate::testutil::fresh_dir("modissue-oom");
        std::fs::create_dir_all(dir.join("crash-reports")).unwrap();
        std::fs::write(
            dir.join("crash-reports").join("crash-2026-12-01_10.00.00-client.txt"),
            concat!(
                "Description: Rendering overlay\n\n",
                "java.lang.OutOfMemoryError: Java heap space\n",
            ),
        )
        .unwrap();

        let issue = diagnose(&dir, &[], Some(SystemTime::now())).expect("该读出一份说明");
        let said = issue.diagnosis.expect("该认出内存溢出");
        assert!(said.contains("内存"), "{said}");
        assert!(
            issue.advice.iter().any(|a| a.contains("内存")),
            "建议要跟着认出来的毛病走：{:?}",
            issue.advice
        );
    }

    #[test]
    fn an_unrecognized_crash_falls_back_to_the_generic_advice() {
        // 认不出来时不能硬编一个结论，但也不能什么都不说。
        let dir = crate::testutil::fresh_dir("modissue-unknown");
        std::fs::create_dir_all(dir.join("crash-reports")).unwrap();
        std::fs::write(
            dir.join("crash-reports").join("crash-2026-12-01_11.00.00-client.txt"),
            "java.lang.NullPointerException: 说不出道理\n",
        )
        .unwrap();

        let issue = diagnose(&dir, &[], Some(SystemTime::now())).expect("该读出一份说明");
        assert!(issue.diagnosis.is_none(), "{:?}", issue.diagnosis);
        assert!(issue.advice == advice_for(Kind::Crashed));
    }

    #[test]
    fn every_kind_has_advice() {
        // 弹窗里如果「建议的处理方式」是空的，那段高度就白占；而且玩家确实需要一条路。
        for kind in [
            Kind::MissingDependency,
            Kind::VersionMismatch,
            Kind::DuplicateMod,
            Kind::IncompatibleSet,
            Kind::Crashed,
            Kind::Unexplained,
        ] {
            let advice = advice_for(kind);
            assert!(!advice.is_empty(), "{kind:?} 没有建议");
            assert!(
                advice.iter().all(|a| !a.trim().is_empty()),
                "{kind:?} 有空白建议"
            );
        }
    }

    #[test]
    fn a_mixin_crash_names_the_mod_in_the_details() {
        // 「有模组注入失败」不给名字等于没说：玩家得知道该移走哪一份。
        let dir = crate::testutil::fresh_dir("modissue-mixin");
        std::fs::create_dir_all(dir.join("crash-reports")).unwrap();
        std::fs::write(
            dir.join("crash-reports").join("crash-2026-12-01_12.00.00-client.txt"),
            concat!(
                "Description: Rendering screen\n\n",
                "Mixin apply for mod sodium-extra failed\n",
            ),
        )
        .unwrap();

        let issue = diagnose(&dir, &[], Some(SystemTime::now())).expect("该读出一份说明");
        assert_eq!(issue.blamed.as_deref(), Some("sodium-extra"));
        assert!(
            issue.advice.iter().any(|a| a.contains("移出")),
            "{:?}",
            issue.advice
        );
    }

    #[test]
    fn a_quiet_crash_still_gets_a_face() {
        // 进程退掉了、日志一个字都没写：这恰恰是玩家眼里「什么都没发生」的那种。
        let dir = crate::testutil::fresh_dir("modissue-unexplained");
        let issue = unexplained(&dir);
        assert_eq!(issue.kind, Kind::Unexplained);
        assert!(!issue.details.is_empty());
        assert!(issue.advice == advice_for(Kind::Unexplained));
    }

    #[test]
    fn a_clean_shutdown_is_left_quiet() {
        // 玩家自己点了退出，日志里会有 Stopping!。这时候弹「异常退出」是打脸。
        let dir = crate::testutil::fresh_dir("modissue-clean");
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        std::fs::write(
            dir.join("logs").join("latest.log"),
            concat!(
                "[Render thread/INFO]: Stopping worker threads\n",
                "[Render thread/INFO]: Stopping!\n",
            ),
        )
        .unwrap();
        assert!(exited_cleanly(&dir));
        assert!(verdict(&dir, SystemTime::now()).is_none());
    }

    #[test]
    fn a_killed_game_is_reported() {
        // 没有 Stopping! 就是没走完关停流程 —— 被杀、被掐、崩了都算。
        let dir = crate::testutil::fresh_dir("modissue-killed");
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        std::fs::write(
            dir.join("logs").join("latest.log"),
            FABRIC_MISSING,
        )
        .unwrap();
        let issue = verdict(&dir, SystemTime::now()).expect("该报出来");
        assert_eq!(issue.kind, Kind::MissingDependency);
    }

    #[test]
    fn a_game_that_left_no_words_still_gets_reported() {
        let dir = crate::testutil::fresh_dir("modissue-nowords");
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        std::fs::write(
            dir.join("logs").join("latest.log"),
            "[Render thread/INFO]: Setting user: Steve\n",
        )
        .unwrap();
        let issue = verdict(&dir, SystemTime::now()).expect("退出没写原因也要报");
        assert_eq!(issue.kind, Kind::Unexplained);
    }

    #[test]
    fn the_pending_ticket_survives_one_reading_only() {
        // 看门狗把「这一局跑在哪」塞给下一次启动；读一次就得撕掉，
        // 否则那个弹窗以后每一局都会跳出来。
        let dir = crate::testutil::fresh_dir("modissue-pending");
        let since = SystemTime::now();
        assert!(arm_pending(&dir, since));
        let taken = take_pending().expect("刚埋下的纸条不该丢");
        assert_eq!(taken.run_dir.as_path(), &*dir);
        assert!(take_pending().is_none(), "读第二次就没有了");
    }

    #[test]
    fn an_old_ticket_is_not_worth_a_popup() {
        // 纸条是「看门狗马上就会带你回来」的凭据，不是一块旧疤。
        // 隔了几天才开机，日志里那点事早就不该再弹到人眼前。
        let dir = crate::testutil::fresh_dir("modissue-stale");
        let fresh = Pending {
            run_dir: dir.to_path_buf(),
            started_ms: now_ms(),
        };
        assert!(fresh.is_fresh());

        let stale = Pending {
            run_dir: dir.to_path_buf(),
            started_ms: now_ms() - PENDING_MAX_AGE.as_millis() as u64 - 1,
        };
        assert!(!stale.is_fresh(), "过了期限就不该再报");
    }

    #[test]
    fn a_ticket_from_the_future_is_still_trusted() {
        // 机器时间被改过（对时、装完双系统）之后，时间戳可能落在未来。
        // 那时候拿它当「过期」丢掉，等于把一次真的崩溃吞了。
        let dir = crate::testutil::fresh_dir("modissue-future");
        let ahead = Pending {
            run_dir: dir.to_path_buf(),
            started_ms: now_ms() + 60_000,
        };
        assert!(ahead.is_fresh());
    }

    /// 当前毫秒时间戳。
    fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }
}