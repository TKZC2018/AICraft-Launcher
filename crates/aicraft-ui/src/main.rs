#![windows_subsystem = "windows"]
//! aicraft-ui —— 图形界面。
//!
//! 结构上刻意保持「UI 只做呈现，逻辑全在 core」：这里不出现版本解析、
//! classpath 拼装之类的代码，那些都在 `aicraft-core` 里测过了。
//!
//! 界面分几页，左侧窄导航切换：
//! - 主页：选版本、按启动，其余什么都不放
//! - 版本管理（可展开分组）
//!   - 目录列表：官方目录 / 当前目录 / 自己加过的目录，切换与添加
//!   - 版本列表：本地版本列表、详情，校验 / 补全 / 删除
//!   - 下载版本：官方清单，搜索、筛选、安装
//! - 设置：版本下载源、下载限速、内存、JVM、Java、日志
//! - 账户：标题栏右上角那个按钮，离线名字与正版登录都在里面
//!
//! 状态机很浅：`Idle` / `Busy`。启动与校验都放到后台线程，
//! 主线程只轮询消息——因为「等待游戏退出」会阻塞，不能卡住 UI。
//!
//! `#![windows_subsystem = "windows"]` 让程序编译成 GUI 子系统：双击时
//! 不弹黑色控制台窗口。代价是 stdout/stderr 没有控制台可写，所以启动
//! 阶段的提示走下面的 `note()`，稍后并进界面日志。

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use egui::{RichText, Vec2};

mod blur;
mod dirs;
mod flow;
mod icons;
mod launchview;
mod manage;
mod offline_skin_ui;
mod packui;
mod queue;
mod resources;
mod ripple;
mod serverui;
mod settings;
mod theme;
mod update_task;
mod versions;
mod window_choice;
mod wipe;
mod wallpaper;
mod wardrobe;
mod wizard;

use aicraft_core::auth::store::{self, AccountStore, StoredAccount};
use aicraft_core::auth::{self, msa};
use aicraft_core::java;
use aicraft_core::launch::{self, Account, LaunchConfig};
use aicraft_core::logging::{self, Level};
use aicraft_core::modrinth::ProjectKind;
use aicraft_core::resolve;
use aicraft_core::rules::RuleContext;
use aicraft_core::server::{CoreKind, Server};
use aicraft_core::settings::{Mirror, Settings};
use aicraft_core::version::parse_version;
use versions::Action;

/// 启动阶段（字体加载等）攒下的提示，等界面建好后并进日志。
///
/// GUI 子系统下没有控制台，`println!` 写 stdout 会因句柄无效而 panic，
/// 所以这里先存内存，不直接打印。
static STARTUP_NOTES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// 「新建服务端」能选哪些游戏版本（只留正式版）。
///
/// 一次就够，但拉清单要联网，所以放后台线程写到这个槽里，
/// 界面每帧顺手取一次——不阻塞绘制。
static SERVER_VERSIONS: Mutex<Option<Vec<String>>> = Mutex::new(None);

/// 「选加载器」那张卡片最少要占的高度。
///
/// 它现在整块顶掉版本清单，所以不靠列表让位；这个数只在窗口被拉得很矮、
/// 卡片内容挤不下时用，保证卡片自己至少有这么高（内容超了它仍然会长）。
const WIZARD_CARD_MIN_H: f32 = 320.0;

fn note(msg: String) {
    if let Ok(mut notes) = STARTUP_NOTES.lock() {
        notes.push(msg);
    }
}

fn take_startup_notes() -> Vec<String> {
    STARTUP_NOTES
        .lock()
        .map(|mut notes| std::mem::take(&mut *notes))
        .unwrap_or_default()
}

/// 应用图标（任务栏、Alt-Tab 用的那一枚，64×64）。
///
/// 直接内嵌裸 RGBA 而不是 PNG/ICO：egui 的 `IconData` 本来就是 RGBA 缓冲，
/// 这样不必为解码图片引入 image/png 依赖。文件由 `target/make_logo.py`
/// 生成，和 exe 里那份 `assets/icon.ico` 同源。
static APP_ICON: &[u8] = include_bytes!("../assets/icon-64.rgba");

/// 把一块裸 RGBA 缓冲转成 egui 的窗口图标。
fn icon_data(bytes: &[u8], side: u32) -> Option<egui::IconData> {
    // 尺寸对不上就当没有图标：宁可少一枚图标，也不要画出一片乱码。
    if bytes.len() != (side * side * 4) as usize {
        return None;
    }
    Some(egui::IconData {
        rgba: bytes.to_vec(),
        width: side,
        height: side,
    })
}

fn app_icon() -> Option<egui::IconData> {
    icon_data(APP_ICON, 64)
}

/// 「这个窗口是被看门狗从游戏结束后拉回来的」。
///
/// 只在启动器自己拉起自己的时候带：`spawn_reopen_watcher` 拼在
/// `-ArgumentList` 里。玩家手点图标启动时不会有这一句，所以正常启动
/// 永远不会去翻「上一局」的旧账。
const AFTER_GAME_FLAG: &str = "--after-game";

/// 命令行里有没有那一句。参数列表单独传进来是为了能测。
fn after_game_flag(mut args: impl Iterator<Item = String>) -> bool {
    args.any(|arg| arg == AFTER_GAME_FLAG)
}

fn main() -> eframe::Result<()> {
    // 离线皮肤辅助进程：启动器自己带隐藏参数拉起，只跑本地只读会话服务，
    // 不建窗口。必须在创建 viewport 之前拦截，否则会闪一下空白窗口。
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = aicraft_core::offline_skin::helper_main(&args) {
        std::process::exit(code);
    }

    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([900.0, 620.0])
        .with_min_inner_size([720.0, 480.0])
        .with_title("AICraft Launcher")
        // 去掉系统标题栏：自己画一条更贴合配色的，拖动/关闭都自己接
        .with_decorations(false)
        // 也不给「可最大化」这个窗口属性。
        //
        // 这一条影响的是真正的窗口样式位（winit 的 `WS_MAXIMIZEBOX`），
        // 而不只是画不画那颗按钮——Windows 的 Aero Snap 正是看它来决定
        // 「拖到屏幕顶边要不要自动铺满」。启动器没有最大化的界面（自绘
        // 标题栏只有最小化与关闭），那这个手势就只剩误触：手一抖甩到顶上，
        // 窗口突然占满整块屏幕，还得再拖回来。
        .with_maximize_button(false);
    if let Some(icon) = app_icon() {
        viewport = viewport.with_icon(icon);
    }

    let options = eframe::NativeOptions {
        viewport,
        // 创建窗口时就居中（eframe 在窗口创建阶段按主显示器尺寸算），
        // 而不是等第一帧再挪：那样会先在系统默认位置闪一下、再跳到中间。
        centered: true,
        // 不让 eframe 记住上次的窗口位置/大小：窗口尺寸与位置由程序决定，
        // 每次启动都落在屏幕正中，而不是「上次随手拖到哪」。
        persist_window: false,
        ..Default::default()
    };

    install_panic_log();

    eframe::run_native(
        "AICraft Launcher",
        options,
        Box::new(|cc| {
            install_fonts(&cc.egui_ctx);
            Ok(Box::new(App::new(&cc.egui_ctx)) as Box<dyn eframe::App>)
        }),
    )
}

/// GUI 子系统没有控制台，panic 默认只会让进程悄悄消失。
/// 装个钩子把崩溃信息写到日志文件，出问题时至少有迹可循。
fn install_panic_log() {
    std::panic::set_hook(Box::new(|info| {
        // 崩溃记录跟其它日志放一起，不进账号目录：那是给「换机器要不要
        // 一起带走」做决定的地方，塞个崩溃堆栈进去只会让人以为坏了。
        let path = log_file_path().with_file_name("panic.log");
        let _ = std::fs::write(&path, format!("{}\n", info));
        logging::error(format!("启动器崩溃: {}", info));
    }));
}

/// 候选 CJK 字体，按优先级排列。
///
/// 全部取自 Windows 自带字体，不随程序分发（避免把 18 MB 字体塞进 exe，
/// 也避免字体授权问题）。运行时从磁盘读取；读不到就退回默认字体 ——
/// 此时界面可用但中文会显示为方块。
///
/// 顺序上把「微软雅黑」放最前：它是 Vista 之后 Windows 的默认中文 UI 字体，
/// 字形和 hinting 在屏幕上最好看。黑体（simhei）作为兜底，因为它几乎
/// 所有 Windows 版本都有。
const CJK_FONT_CANDIDATES: &[&str] = &[
    r"C:\Windows\Fonts\msyh.ttc",
    r"C:\Windows\Fonts\msyh.ttf",
    r"C:\Windows\Fonts\simhei.ttf",
    r"C:\Windows\Fonts\Deng.ttf",
    r"C:\Windows\Fonts\simsun.ttc",
];

/// 候选等宽字体（日志、JVM 参数这类要对齐的正文）。
///
/// Consolas 从 Vista 起就在，字形宽度一致、容易分辨 `0`/`O` 和 `1`/`l`。
const MONO_FONT_CANDIDATES: &[&str] = &[
    r"C:\Windows\Fonts\consola.ttf",
    r"C:\Windows\Fonts\lucon.ttf",
];

/// 候选符号字体，排在最后兜底。
///
/// 界面里用到 `→`、`…`、`⟲`（egui 的重置按钮）以及模组名里的 emoji
/// （如 `Jade 🔍`）。实测微软雅黑**没有** U+23F7/U+27F2/U+1F50D 这些码位，
/// 而 `seguisym.ttf` 全都有 —— 它从 Win7 起就是系统组件，可以放心依赖。
const SYMBOL_FONT_CANDIDATES: &[&str] = &[
    r"C:\Windows\Fonts\seguisym.ttf",
    r"C:\Windows\Fonts\seguiemj.ttf",
];

/// 字体在 egui 里的名字（`FontDefinitions::font_data` 的键）。
const FONT_CJK: &str = "cjk";
const FONT_MONO: &str = "mono";
const FONT_SYMBOLS: &str = "symbols";

/// 搭一套自己的字体链。
///
/// **为什么不用 egui 自带的 `default_fonts`**：它把四个跨平台的演示字体
/// （约 1.42 MB）直接编进 exe，而启动器本来就得从系统读中文字体。自己搭
/// 同样的功能只花几百字节的代码，而且挑的都是 Windows 自带字体。
fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::empty();

    // 微软雅黑这类 CJK 方块字在 egui 默认的行高里会微微下沉，一行中文
    // 看着比框的中心低一点。给 CJK 字体加一点**向上**的偏移把它提回来：
    // `y_offset_factor` 正值是往下，所以要往上就得用负数。
    // （之前试 0.1 往下压，tooltip 反而更靠下，方向搞反了。）
    let cjk = load_first(CJK_FONT_CANDIDATES).map(|(path, bytes)| {
        fonts.font_data.insert(
            FONT_CJK.to_owned(),
            std::sync::Arc::new(egui::FontData::from_owned(bytes).tweak(egui::FontTweak {
                y_offset_factor: -0.06,
                ..Default::default()
            })),
        );
        path
    });

    // 等宽字体不做偏移：它要跟边框、缩进对齐，动一下整块日志就歪了。
    let mono = load_first(MONO_FONT_CANDIDATES).map(|(path, bytes)| {
        fonts.font_data.insert(
            FONT_MONO.to_owned(),
            std::sync::Arc::new(egui::FontData::from_owned(bytes)),
        );
        path
    });

    let symbols = load_first(SYMBOL_FONT_CANDIDATES).map(|(path, bytes)| {
        fonts.font_data.insert(
            FONT_SYMBOLS.to_owned(),
            std::sync::Arc::new(egui::FontData::from_owned(bytes)),
        );
        path
    });

    // 回退顺序就是这里的先后：先用写正文的那一族，缺字再往后找。
    // 等宽族把 CJK 排在 mono 之后 —— 日志里中文和英文混着写，
    // 中文只能落到 cjk，英文必须留在 mono 才有对齐感。
    let proportional: [&str; 2] = [FONT_CJK, FONT_SYMBOLS];
    let monospace: [&str; 3] = [FONT_MONO, FONT_CJK, FONT_SYMBOLS];
    let chains: [(egui::FontFamily, &[&str]); 2] = [
        (egui::FontFamily::Proportional, &proportional),
        (egui::FontFamily::Monospace, &monospace),
    ];
    for (family, chain) in chains {
        let list: Vec<String> = chain
            .iter()
            .filter(|name| fonts.font_data.contains_key(**name))
            .map(|name| (*name).to_owned())
            .collect();
        if !list.is_empty() {
            fonts.families.insert(family, list);
        }
    }

    if fonts.families.is_empty() {
        // 一个字体都没读到：装一套空的只会让界面彻底空白，不如留着
        // egui 的默认（没有 default_fonts 时是空的），并明确告诉玩家。
        note("警告：未找到可用的中文字体，界面中的中文可能显示为方块".to_string());
        return;
    }

    ctx.set_fonts(fonts);
    note(format!(
        "字体已就绪 —— 中文: {}，等宽: {}，符号: {}",
        cjk.as_deref().unwrap_or("未找到"),
        mono.as_deref().unwrap_or("未找到"),
        symbols.as_deref().unwrap_or("未找到"),
    ));
}

/// 读取候选列表里第一个能用的字体文件。
fn load_first(candidates: &[&str]) -> Option<(String, Vec<u8>)> {
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            // 简单校验：字体文件不会小于几 KB，空文件说明读取失败
            if bytes.len() > 4096 {
                return Some(((*path).to_string(), bytes));
            }
        }
    }
    None
}

/// 侧栏用的版本摘要。只存展示需要的字段，避免持有完整清单。
#[derive(Clone)]
struct VersionEntry {
    name: String,
    /// 挂的加载器；纯原版为 None。
    ///
    /// 扫描时就算好：界面每帧都要画那枚标签，
    /// 每帧去读一次版本 json 是白花的磁盘寻道。
    loader: Option<aicraft_core::loader::LoaderKind>,
}

/// 后台任务回传的消息。
enum TaskMsg {
    Log(String),
    /// 下载进度：已完成数 / 总数，以及累计字节
    Progress {
        done: usize,
        total: usize,
        bytes: u64,
    },
    /// 加载器阶段能算出比例的进度（预置库、补下缺的库）
    LoaderTick {
        done: usize,
        total: usize,
        bytes: u64,
    },
    /// 加载器阶段说不清进度的一句话（跑 java 安装器）
    LoaderPhase(String),
    /// 启动游戏走到第几步了：(第几步, 共几步, 说明)
    LaunchPhase {
        step: usize,
        total: usize,
        label: String,
    },
    /// 向导里某个加载器的可用版本列表已取到
    LoaderVersions {
        game_version: String,
        kind: aicraft_core::loader::LoaderKind,
        list: Vec<aicraft_core::loader::LoaderVersion>,
    },
    /// 向导里某个加载器版本列表拉取失败
    LoaderFailed(String),
    /// 版本升级跑完了：Ok 带报告，Err 是失败原因
    Upgraded(Result<aicraft_core::upgrade::UpgradeReport, String>),
    /// 某个版本安装完成，需要刷新本地列表
    Installed,
    /// 模组更新检查：某个文件的真实进度（`generation` 是任务代号，过期消息丢弃）
    ModScanProgress {
        generation: u64,
        event: aicraft_core::modupdate::FileProgress,
    },
    /// 更新下载：开始处理某一行（新文件名与总字节数）
    ModUpdateFile {
        generation: u64,
        index: usize,
        filename: String,
        total_bytes: Option<u64>,
    },
    /// 更新下载：当前这一行已落盘的字节数（`.part` 长度）
    ModUpdateBytes { generation: u64, bytes: u64 },
    /// 更新下载：某一行结束（成功或失败）
    ModUpdateDone { generation: u64, index: usize, ok: bool },
    /// 模组更新检查的结果（已筛成「确实有新版的那些」）
    ModUpdates {
        generation: u64,
        list: Vec<aicraft_core::modupdate::Check>,
    },
    /// 一次（或一批）模组更新的结果：(成功几个, 失败几句)
    ModUpdated {
        generation: u64,
        done: usize,
        failed: Vec<String>,
    },
    /// 模组下载（新「模组下载」任务窗口）：当前这一行结束——成功带落盘路径，失败带原因。
    /// 只从 `App::mod_download_rx` 回来（一次一个文件），不走全局 `rx`。
    ModDownloadDone {
        generation: u64,
        index: usize,
        result: Result<PathBuf, String>,
    },
    /// 校验跑完了，带上发现的问题数（0 表示全好，不必打扰用户）
    Verified {
        version: String,
        problems: usize,
    },
    /// 启动前自动续期成功，界面要同步成新账号
    Account(Account),
    /// 这次启动有一句话得摆在玩家眼前（比如续期没成功、只能离线进）
    LaunchWarning(String),
    /// 第三方登录有结果了
    ThirdParty(Result<aicraft_core::auth::yggdrasil::Session, String>),
    /// 启动时发现缺某个主版本的 Java（`major` 是版本要求的那个）
    JavaMissing {
        major: u32,
    },
    /// 设置里钉死的 Java 和这个版本要的对不上（`actual` 是问出来的主版本，问不出为 None）
    JavaMismatch {
        major: u32,
        path: PathBuf,
        actual: Option<u32>,
    },
    /// 自动下载的 Java 装好了（Ok 带装好的运行时，Err 是原因）
    JavaInstalled(Result<aicraft_core::java::JavaRuntime, String>),
    /// 游戏进程起来了，带上它的 pid（启动器可能按设置退出去）
    GameRunning(u32),
    /// 等游戏窗口的结果：`shown` 为假表示进程先没了、或者等到超时
    GameWindow {
        pid: u32,
        shown: bool,
    },
    /// 启动失败时从日志里读出来的原因（模组冲突 / 缺前置 / 崩溃）
    LaunchIssue(aicraft_core::modissue::Issue),
    /// 导出整合包跑完了：Ok 带落到盘上的路径与统计，Err 是失败原因。
    Exported(Result<aicraft_core::packexport::ExportReport, String>),
    Finished(Result<(), String>),
}

/// 登录后台线程回传的消息。
enum LoginMsg {
    /// 设备码：去哪个网址、抄哪个码、微软附带的整句提示
    DeviceCode {
        uri: String,
        code: String,
        message: String,
    },
    /// 浏览器登录已开始，把授权链接给用户（自动打开失败时能手动点）
    BrowserUrl(String),
    /// 中间阶段提示（比如自动打开浏览器失败）
    Status(String),
    /// 微软登录走到第几跳了（换令牌的那四步）
    Phase(aicraft_core::auth::LoginPhase),
    Done(Result<aicraft_core::MinecraftAccount, String>),
}

/// 「Java 不对」那张弹窗的状态。
///
/// 两种来历共用一套字段：
/// - 机器上根本没有这个主版本（`path` 为 None）—— 可以问一句「要不要我下给你」；
/// - 设置里钉死了一个 Java，但主版本和这个版本要的不一样（`path` 有值）。
struct JavaPrompt {
    /// 这个版本要的 Java 主版本。
    major: u32,
    /// 玩家自己在设置里钉死的那个 Java；None 表示「本机压根没这个版本」。
    path: Option<PathBuf>,
    /// 钉死那份 Java 探测出来的主版本。None 表示探测不到（不是能跑 `-version` 的 Java）。
    actual: Option<u32>,
    /// 点过「下载安装」之后，卡片上那句进度话（也用来把按钮变成灰的）。
    progress: Option<String>,
    /// 装失败了的那句话。Some 的时候不再转圈，让玩家能重试。
    error: Option<String>,
}

/// 落点上已经有同名文件，等着玩家回答「要不要换掉」。
///
/// 存着整份 [`queue::Request`] 而不是几个字段：玩家点「替换」之后要原样把
/// 它交给队列，中间不该再拼一次。
struct ReplaceAsk {
    want: queue::Request,
    /// 盘上那个同名文件叫什么（可能带 `[中文名]` 前缀，也可能和下载的不完全一样）。
    existing: String,
    /// 它的完整路径。新下载的叫另一个名字时，成功之后要把这一份删掉。
    old_path: PathBuf,
    /// 它会在哪儿 —— 弹窗里要说清楚「换的是哪个目录里的那一份」。
    dest: PathBuf,
}

/// 模组下载（新「模组下载」任务窗口）的一份文件：要下什么、装进哪、要不要替换。
#[derive(Clone)]
struct ModDownloadJob {
    /// 在任务视图 `rows` 里的序号：`begin_download` / `append_download` 时按顺序分配，
    /// 进度事件的 `index` 与活动行 `active` 都用它。
    index: usize,
    file: aicraft_core::modrinth::ModFile,
    /// 落盘文件名（带中文前缀），窗口里显示的名字。
    filename: String,
    /// 落盘时加在文件名前面的中文名。
    chinese: Option<String>,
    /// 装进哪个实例。
    target: String,
    /// 玩家确认替换盘上那份同名文件。
    replace: bool,
    /// 旧文件的完整路径：新的落稳后才删（只在 `old != dest` 时）。
    obsolete: Option<PathBuf>,
}

/// 模组下载的排队与派发状态（只在主线程里改；纯状态，不碰线程 / 网络 / 磁盘）。
///
/// 旧队列一次最多跑三份；任务窗口里只有一个活动行，所以这里**一次只派发一个文件**：
/// `pending` 按点击顺序排队，`next_pending` 取出的那一份记在 `active` 上，线程结束后
/// `take_active` 再取下一份。`generation` / `cancel` 与 `update_tasks` 里的 Download 视图
/// 一一对应；取消、完成或新一轮开始时整体清空。
#[derive(Default)]
struct ModDownloadBoard {
    pending: std::collections::VecDeque<ModDownloadJob>,
    active: Option<ModDownloadJob>,
    generation: Option<u64>,
    cancel: Option<aicraft_core::cancel::CancelToken>,
    done: usize,
    failed: usize,
}

impl ModDownloadBoard {
    /// 这一轮里是否已有同一份文件（按 url 认）：正在下或还在排队。
    fn holds(&self, url: &str) -> bool {
        self.active.as_ref().is_some_and(|job| job.file.url == url)
            || self.pending.iter().any(|job| job.file.url == url)
    }

    fn push(&mut self, job: ModDownloadJob) {
        self.pending.push_back(job);
    }

    /// 取出队首并记为活动作业（调用方随后起线程）。没有排队时返回 `None`。
    fn next_pending(&mut self) -> Option<ModDownloadJob> {
        let job = self.pending.pop_front()?;
        self.active = Some(job.clone());
        Some(job)
    }

    fn take_active(&mut self) -> Option<ModDownloadJob> {
        self.active.take()
    }

    /// 清掉这一轮的全部状态（取消 / 完成 / 被新任务顶替）。
    fn clear(&mut self) {
        self.pending.clear();
        self.active = None;
        self.generation = None;
        self.cancel = None;
        self.done = 0;
        self.failed = 0;
    }
}

/// 新点的一份模组下载该怎样进任务窗口。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModDownloadEntry {
    /// 并进正在进行的「模组下载」任务：排队，保持窗口当前的最小化 / 展开状态。
    Append,
    /// 开一轮新的「模组下载」：没有任务，或旧的下载已在完成停留（先收起它）。
    Start,
    /// 当前是检查更新 / 更新下载任务：不覆盖、不合并，提示稍后再下。
    Blocked,
}

/// 按任务窗口现状决定一份新模组下载怎么进（纯函数）。
fn mod_download_entry(kind: Option<update_task::TaskKind>, running: bool) -> ModDownloadEntry {
    match kind {
        Some(update_task::TaskKind::Download) if running => ModDownloadEntry::Append,
        Some(update_task::TaskKind::Download) => ModDownloadEntry::Start,
        Some(update_task::TaskKind::Check | update_task::TaskKind::Update) => {
            ModDownloadEntry::Blocked
        }
        None => ModDownloadEntry::Start,
    }
}

/// 这种资源是否走新的「模组下载」任务窗口：只迁移模组；资源包、光影、数据包、整合包
/// 继续走原来的下载队列与旧面板。
fn download_via_task(kind: ProjectKind) -> bool {
    matches!(kind, ProjectKind::Mod)
}

/// 把一份模组下载请求整理成（任务行, 待下载作业）。没有安装目标时返回 `None`。
fn mod_download_job(
    want: &queue::Request,
    index: usize,
) -> Option<(update_task::TaskFile, ModDownloadJob)> {
    let target = want.target.clone()?;
    let filename =
        aicraft_core::modrinth::titled_filename(&want.file.filename, want.chinese.as_deref());
    let task_file = update_task::TaskFile {
        filename: filename.clone(),
        total_bytes: want.file.size,
    };
    let job = ModDownloadJob {
        index,
        file: want.file.clone(),
        filename,
        chinese: want.chinese.clone(),
        target,
        replace: want.replace,
        obsolete: want.obsolete.clone(),
    };
    Some((task_file, job))
}

/// 模组下载这一轮收尾时给资源页的一句提示（第二项：true = 全部顺利，false = 有失败）。
fn mod_download_notice(done: usize, failed: usize) -> (String, bool) {
    if failed == 0 {
        (format!("模组下载完成：{done} 个文件"), true)
    } else if done == 0 {
        (format!("{failed} 个模组下载失败（详见日志）"), false)
    } else {
        (format!("已下载 {done} 个，{failed} 个失败（详见日志）"), false)
    }
}

/// 一次导出整合包的参数：挑好保存位置之后，后台任务照着它打包。
struct ExportJob {
    instance: String,
    format: aicraft_core::packexport::ExportFormat,
    name: String,
    version: String,
    /// 玩家在导出对话框里勾中的顶层条目。
    include: Vec<String>,
}

/// 手动钉死的 Java 与这个版本要的主版本之间的关系。
///
/// 只看主版本：Minecraft 的版本清单里也只声明到这一层（`javaVersion.majorVersion`）。
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum JavaVerdict {
    /// 正好是要的那个，什么都别说。
    Match,
    /// 比要的老：字节码版本对不上，直接起不来。
    Older,
    /// 比要的新：一般能跑（字节码向后兼容），个别模组会挑。
    Newer,
    /// 探测不到版本 —— 路径在，但不是一份能跑的 Java。
    Unknown,
}

/// 主版本对不对得上。
fn java_verdict(required: u32, actual: Option<u32>) -> JavaVerdict {
    match actual {
        None => JavaVerdict::Unknown,
        Some(major) if major == required => JavaVerdict::Match,
        Some(major) if major < required => JavaVerdict::Older,
        Some(_) => JavaVerdict::Newer,
    }
}

/// 登录对话框的界面状态。`App::login` 为 None 表示对话框没开。
struct LoginState {
    busy: bool,
    /// 设备码信息：(verification_uri, user_code)
    device_code: Option<(String, String)>,
    /// 设备码是否已经放进系统剪贴板（决定那句提示是「直接粘贴」还是「自己输入」）。
    device_copied: bool,
    /// 设备码登录时浏览器有没有自动打开。
    device_opened: bool,
    device_message: String,
    browser_url: Option<String>,
    status: String,
    error: Option<String>,
    /// 现在走到哪一跳了（换 Xbox Live → XSTS → Minecraft → 档案）。
    /// 微软登录要跨好几次网络往返，没有它界面就只剩一句不动的话。
    phase: Option<aicraft_core::auth::LoginPhase>,
    rx: Option<Receiver<LoginMsg>>,
    /// 这次登录的取消开关。等浏览器回调是分钟级的，设备码要十几分钟 ——
    /// 玩家关了授权页、或者发现开错了号，得能叫停。
    cancel: Option<aicraft_core::cancel::CancelToken>,
    /// 这次登录是不是玩家自己取消的。取消不该在界面上留一行红字。
    cancelled: bool,
}

impl Drop for LoginState {
    fn drop(&mut self) {
        // 界面不再关心这次登录了（关了账户页、或者已经登进去），
        // 后台线程就别再傻等：设备码那条路一次能等十几分钟。
        if let Some(token) = &self.cancel {
            token.cancel();
        }
    }
}

/// 账户页左侧的两个分区。
#[derive(Clone, Copy, PartialEq, Eq)]
enum AccountSection {
    /// 账号列表：已经加过的那些，点一行就切过去
    List,
    /// 离线账户：起个名字就能玩
    Offline,
    /// 微软账户：微软登录
    Official,
    /// 第三方账户：皮肤站（authlib-injector）
    ThirdParty,
}

impl AccountSection {
    /// 左栏里平级排开的几个页签。`List` 不在里面：它现在挂在
    /// 左栏顶部那块「当前账户」上，点一下就到。
    const ALL: [AccountSection; 3] = [
        AccountSection::Official,
        AccountSection::Offline,
        AccountSection::ThirdParty,
    ];

    fn label(self) -> &'static str {
        match self {
            AccountSection::List => "账号",
            AccountSection::Offline => "离线账户",
            AccountSection::Official => "微软账户",
            AccountSection::ThirdParty => "第三方登录",
        }
    }
}

/// 账户页里的按钮动作。页面闭包里不能直接调 `&mut self` 的方法，
/// 先记下来，出闭包再执行。
enum AccountAction {
    /// 切换当前使用的账号（存的是 UUID）
    Switch(String),
    /// 从列表里删掉一个账号（存的是 UUID）；真正删除前要再问一次
    Remove(String),
    /// 给这个账号续一次期（存的是 UUID）；令牌过期了才有意义
    Refresh(String),
    SaveName,
    AddThirdParty,
    Device,
    Browser,
    /// 打开官方购买页（Minecraft: Java & Bedrock Edition）
    Buy,
    ReopenBrowser,
    /// 叫停这次登录（浏览器回调可能等五分钟，设备码能等十几分钟）
    CancelLogin,
    Close,
}

/// 左侧导航选中的页面。
///
/// 「版本管理」不是页面，是左侧导航里的一层目录：进了它，导航栏整体换成
/// 「目录列表」（`Dirs`）、「版本列表」（`Versions`）和「下载版本」（`Download`）
/// 三项，各自画在右边那块正文里。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Home,
    Dirs,
    Versions,
    Download,
    Resources,
    Settings,
    /// 个性化：目前只有「要不要播放换页动画」这一条，做成独立一页
    /// 而不是塞进设置里，是给以后的外观偏好留位置。
    Personalize,
    /// 拓展功能 → 服务端管理（「拓展功能」本身不是页面）
    Servers,
}

/// 首页版本卡片的**固定高度**。
///
/// 高度不能跟着内容走：换版本时名字一长一短，卡片跟着长高变矮，版面上
/// 一个静止的方块忽大忽小，比右边留白扎眼得多。这里锁死，只有宽度随名字变。
///
/// 92 是从原先的正方形边长继承来的 —— 标签行（12px 字号 + 上沿 12px）
/// 加名字行（26px 字号）刚好装下，再矮名字会顶到下沿。
const VERSION_CARD_HEIGHT: f32 = 92.0;

/// 首页版本卡片的最小宽度。
///
/// 名字很短（`26.3`）时也不能窄成一条细棍：要装得下「当前版本」四个字、
/// 一道缝、一颗齿轮。比 92 小是给长名字留的余量 —— 宽度只增不减。
const VERSION_CARD_MIN_WIDTH: f32 = 92.0;

/// 版本卡片左右内边距。
///
/// 12 而不是 20：宽度是「内边距 + 名字 + 齿轮」三者之和，短名字时才不会
/// 拖出一条长尾巴 —— 名字字号不能动（26 是标题级），齿轮已经压到 26，
/// 剩下的就是内边距。
const VERSION_CARD_PAD_X: f32 = 12.0;

/// 「当前版本」那行小标签离卡片上沿多远。
///
/// 12 让标签贴着左上角，把中间整块让给名字；再小会顶到圆角上。
const VERSION_CARD_TOP_INSET: f32 = 12.0;

/// 顶行标签与齿轮之间那道缝。
const VERSION_CARD_TOP_GAP: f32 = 10.0;

/// 卡片里那颗齿轮的边长。
///
/// 比首页标题旁那颗（34）小一号：它只是卡片里的附属动作，
/// 占 34 像素会把整张卡撑成一条长条。
const VERSION_CARD_GEAR_SIDE: f32 = 26.0;

/// 齿轮占的横向空间（边长 + 它前面那道缝）。
///
/// 量宽度时要把它算进去，否则名字后面那颗齿轮会顶出卡片右沿。
const VERSION_CARD_GEAR_W: f32 = VERSION_CARD_GEAR_SIDE + 4.0;

/// 版本卡片的尺寸：**高永远不变，只有宽跟着内容走**。
///
/// 单独拎出来是为了能被测到 —— 卡片高矮随名字变化这件事，靠肉眼看截图
/// 很难发现（尤其名字长度差不多的时候），得让断言盯着这个不变量。
fn version_card_size(content_w: f32) -> egui::Vec2 {
    let width = (VERSION_CARD_PAD_X * 2.0 + content_w).max(VERSION_CARD_MIN_WIDTH);
    egui::vec2(width, VERSION_CARD_HEIGHT)
}

/// 启动入场时版本卡片从多高处落下来（逻辑像素）。
///
/// 卡片本身才一百出头高，起始位置再往上就飞出窗口了，玩家只会看到它凭空
/// 出现。28 大约是它高度的四分之一，够看出「从上面下来」，又不出画。
const VERSION_CARD_DROP: f32 = 28.0;

/// 启动入场时右下角两颗按钮从多低处升上来。
///
/// 起始位置在窗口底边之外一点，看着像是从屏幕下方顶进来；再低就只是
/// 「先看不见、再出现」，没有升起的意味了。
const BAND_RISE: f32 = 56.0;

/// 换页过渡的时长（秒）。
///
/// 再长一点就能看出「慢」，再短一点肉眼又分不清是淡入还是直接跳过去。
const PAGE_FADE_SECS: f32 = theme::SLOW_SECS;

/// 界面在等的时候，两帧之间隔多久；`None` 表示「现在就要下一帧」。
///
/// 这里曾经只有一句「等 120ms 再回来看一眼」，把两种完全不同的等摊在了一起：
/// 等后台任务回话，120ms 一次足够；播动画，则每一帧都得来。
/// 480ms 的水花按 120ms 一步只摊到四帧，看上去就是幻灯片。
/// 所以「有动画在放」必须是另一个答案，而不是同一个延时的另一段路。
fn idle_repaint_gap(animating: bool) -> Option<std::time::Duration> {
    if animating {
        None
    } else {
        Some(std::time::Duration::from_millis(120))
    }
}

/// 换页过渡的透明度曲线：开头快、收尾慢，内容先浮出来、再稳住。
fn fade_alpha_at(progress: f32) -> f32 {
    let t = progress.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// 侧栏在「一级 / 二级目录」之间换层时的过渡时长（秒）。
///
/// 换层不再左右推：宽度不变，旧的一层在前半程淡出、新的一层在后半程淡入。
/// 和栏宽过渡同一拍（[`theme::MID_SECS`]），整栏的字换得干脆又不生硬。
const NAV_SWITCH_SECS: f32 = theme::MID_SECS;

/// 左侧导航的宽度（图标 + 文字）。
///
/// 管理页的左栏比它宽（`manage.rs` 的 `NAV_WIDTH` = 178），进管理页时
/// 用 [`theme::NavTween`] 从这里过渡过去，见 `manage::page`。
pub(crate) const NAV_WIDTH: f32 = 146.0;

/// 启动器启动时侧栏「弹出来」从哪儿滑进来：整栏先藏在窗口左沿外面，再一路向右回到原位。
///
/// 负 x = 起点在最终位置的左边。只在启动器启动那一次播（见 [`SidebarMotion`]）；
/// 从管理页返回、关闭账户页都改成「宽度收到 146 + 文字淡入」，不再滑入。
const NAV_ENTER_FROM: egui::Vec2 = egui::vec2(-NAV_WIDTH, 0.0);

/// 左侧导航的左右内边距。
const NAV_MARGIN: i8 = 10;

/// 账户页左栏的宽度。和管理页左栏一样是宽侧栏（178），右边那条线不该被拖动。
const ACCOUNT_NAV_W: f32 = 178.0;

/// 主界面侧栏的动效：启动那一次的弹出滑入，以及被整页盖住后重新出现时的
/// 宽度 + 文字过渡。两者分开记，绝不互相顶替。
///
/// - `pop_at`：整栏从窗口左沿外滑入，只在启动器启动那一次起跑（[`Self::at_startup`]）。
///   一旦主界面被管理页／账户页整页盖住（[`Self::cover`]）就作废，之后返回不再重播。
/// - `returning`：宽度从上一块左栏的宽度收到 146、文字同步淡入；从管理页返回
///   （[`Self::return_from`]）或账户页收完后（[`Self::appear_after_account`]）起跑。
///   之后换页、换分区都不碰它。
struct SidebarMotion {
    pop_at: Option<theme::Clock>,
    returning: theme::NavTween,
}

impl SidebarMotion {
    /// 返回过渡停在站定态（主界面导航宽 146、文字完全可见）。
    fn settled() -> Self {
        Self {
            pop_at: None,
            returning: theme::NavTween::settled(theme::NavShape::new(NAV_WIDTH, 1.0)),
        }
    }

    /// 启动器启动：弹出滑入起跑；返回过渡停在站定态。
    fn at_startup() -> Self {
        Self {
            pop_at: Some(theme::Clock::new()),
            ..Self::settled()
        }
    }

    /// 主界面被整页盖住：启动滑入就此作废，回来不再重播。
    fn cover(&mut self) {
        self.pop_at = None;
    }

    /// 从管理页返回：宽度从 `from`（管理页左栏这一刻的宽度）收到 146，文字淡入。
    fn return_from(&mut self, from: f32) {
        self.returning.start(
            theme::NavShape::new(from, 0.0),
            theme::NavShape::new(NAV_WIDTH, 1.0),
        );
    }

    /// 账户页退场收完后：账户页左栏已经收到 146 并淡出，主界面这一栏从 146
    /// 把文字淡入（宽度不再变）。
    fn appear_after_account(&mut self) {
        self.returning.start(
            theme::NavShape::new(NAV_WIDTH, 0.0),
            theme::NavShape::new(NAV_WIDTH, 1.0),
        );
    }

    /// 这一帧：启动滑入的进度（同 [`theme::intro_progress`]，None = 不在滑入）与侧栏形态。
    fn frame(
        &mut self,
        animate: bool,
        ctx: &egui::Context,
    ) -> (Option<f32>, theme::NavShape) {
        let pop = theme::intro_progress(&mut self.pop_at, animate, ctx);
        let shape = self.returning.shape(animate, ctx);
        (pop, shape)
    }
}

/// 推进一步账户页左栏的形变，返回这一帧的形态以及退场是否刚好收完。
///
/// 进页：146、文字透明 → 178、文字完全可见；退场：由调用方给的反向 tween
/// （178→146、文字淡出）收完时 `done` 为真 —— 账户页下一帧开头才真正收起。
/// 和主界面侧栏共用 [`theme::NavTween`]：同一个时钟、同一条三次缓出、同一个时长。
fn account_nav_step(
    tween: &mut theme::NavTween,
    closing: bool,
    animate: bool,
    ctx: &egui::Context,
) -> (theme::NavShape, bool) {
    let shape = tween.shape(animate, ctx);
    let done = closing && !tween.running();
    (shape, done)
}

/// 把后台回报的「校验资源」结果分给该看见它的那层界面，返回是否走了成功提示。
///
/// - 全部完整（`problems == 0`）：只有校验的正是眼前这份管理页时，才让它在页头
///   弹出几秒后自动消失的提示；别的实例的结果、或者已经退出管理页的结果都不显示。
/// - 发现 `problems > 0` 个问题：仍然交给原来的确认弹窗（`verify_prompt`），行为
///   不变；同时让管理页把同一实例上还没消失的成功提示收掉，免得两层说法并存。
fn apply_verified(
    verify_prompt: &mut Option<(String, usize)>,
    manage: Option<&mut manage::State>,
    version: &str,
    problems: usize,
) -> bool {
    let noticed = manage.is_some_and(|state| state.notice_verified(version, problems));
    if problems > 0 {
        *verify_prompt = Some((version.to_string(), problems));
    }
    noticed
}

/// 退出管理页时该落到哪一页。
///
/// `None` 表示「别动页号」——从版本列表进来的，侧栏本来就停在版本列表上。
/// 从首页那颗齿轮进来的则必须显式落回 [`Page::Home`]：管理页盖住整个窗口时
/// 侧栏是藏着的，看不出页号，来路得靠管理页自己记着（`manage::State::from_home`）。
fn page_after_manage_close(from_home: bool) -> Option<Page> {
    from_home.then_some(Page::Home)
}

/// 从管理页点「下载模组」绕去资源页之前，先算好管理页关闭后该落回哪一页。
///
/// 从首页齿轮进来的仍回首页；从版本列表、目录列表等进来的回进入管理页前的
/// 那一页（`underlying` 是当时的 `self.page`）。`DownloadMods` 会把 `self.page`
/// 改成 [`Page::Resources`] 去显示下载页，所以这笔账必须在离开前记下来。
fn manage_return_page(from_home: bool, underlying: Page) -> Page {
    if from_home { Page::Home } else { underlying }
}

/// 从资源页绕回管理页时，重建管理页的 `(落点页, 是否算从首页来)`。
///
/// 没有存过落点（调试口子 `AICRAFT_RES_FROM` 直接跳资源页）时退回首页，
/// 不会停回资源页。从首页齿轮来的落点是 [`Page::Home`]，`from_home` 要一起
/// 恢复成真，关闭管理页时 `page_after_manage_close(true)` 才会把页号落回首页；
/// 从版本列表/目录列表来的 `from_home` 为假，关闭管理页时页号保持恢复出的底层页。
fn restored_manage_origin(return_page: Option<Page>) -> (Page, bool) {
    let page = return_page.unwrap_or(Page::Home);
    (page, page == Page::Home)
}

/// 从管理页点「下载模组」绕道资源页时，暂存管理页关闭后该落回的底层页。
///
/// `DownloadMods` 把 `self.page` 改成 [`Page::Resources`]，把进入管理页前的
/// 页号丢了；这里先记着，资源页点返回时一次性取走。和 `resources.came_from`
/// 成对：侧栏正常进资源页、直接打开管理页时清掉，避免上一趟的落点影响之后的导航。
#[derive(Default)]
struct ResourcesDetour {
    return_page: Option<Page>,
}

impl ResourcesDetour {
    /// 离开管理页去资源页之前记下：从首页齿轮进来的回首页，否则保留底层页。
    fn remember(&mut self, from_home: bool, underlying: Page) {
        self.return_page = Some(manage_return_page(from_home, underlying));
    }

    /// 资源页点返回、重建管理页时取走落点：只用一次。
    fn take(&mut self) -> Option<Page> {
        self.return_page.take()
    }

    /// 正常进资源页或直接打开管理页：上一趟的绕道到此为止。
    fn clear(&mut self) {
        self.return_page = None;
    }
}

/// 把「一页刚出现」的那几份时间戳一起归零，让整套进场从头播一遍。
///
/// 换页时由 [`App::page_fade`] 调用；离开管理页时由 [`App::leave_manage`]
/// 调用。两处必须播的是同一套：只重设其中几份，页头落位了、列表却直接
/// 落位，或者反过来，一眼就看出是两截。
///
/// 收成一个函数而不是在调用点各写七行，是为了让「重播」这件事有唯一一份
/// 定义 —— 漏掉一份就是一条只在某种进出路径上才出现的怪相。
fn restart_entrance(
    fade: &mut Option<theme::Clock>,
    head: &mut Option<theme::Clock>,
    rows: &mut Option<theme::Clock>,
    dirs: &mut Option<theme::Clock>,
    settings: &mut Option<theme::Clock>,
    personalize: &mut Option<theme::Clock>,
    versions: &mut Option<theme::Clock>,
) {
    *fade = Some(theme::Clock::new());
    *head = Some(theme::Clock::new());
    *rows = Some(theme::Clock::new());
    *dirs = Some(theme::Clock::new());
    *settings = Some(theme::Clock::new());
    *personalize = Some(theme::Clock::new());
    *versions = Some(theme::Clock::new());
}

impl Page {
    /// 这一页是否属于「版本管理」那一组（用来给分组标题上色）。
    fn in_versions_group(self) -> bool {
        matches!(self, Page::Dirs | Page::Versions | Page::Download)
    }

    /// 这一页是否属于「资源下载」那一组。
    ///
    /// 资源下载也不是单页，而是模组 / 资源包 / 光影包三页共用一条导航，
    /// 和「版本管理」一样：进去之后整栏换成那三项。
    fn in_resources_group(self) -> bool {
        self == Page::Resources
    }

    /// 这一页是否属于「拓展功能」那一组。
    fn in_more_group(self) -> bool {
        self == Page::Servers
    }

    /// 导航栏此刻该显示哪一组内容。
    ///
    /// 0 是一级那六项，其余各是一套二级目录。换组时导航整块重画，
    /// 过渡动画就靠这个值判断「内容换过了」。
    fn nav_group(self) -> u8 {
        if self.in_versions_group() {
            1
        } else if self.in_resources_group() {
            2
        } else if self.in_more_group() {
            3
        } else {
            0
        }
    }
}

/// 后台取头像回传的一条结果：账号 UUID 与那张脸（失败时带着原因）。
type SkinResult = (String, Result<Vec<u8>, String>);

/// 后台给一个账号续期的结果：UUID、新名字（成功）或一句话（失败）。
///
/// 成功也要带名字回来：皮肤站那边玩家可能改过名，续期是唯一会顺带发现
/// 这件事的时机。
type RefreshResult = (String, Result<String, String>);

/// 后台解背景图回传的一条结果：文件记号（长度:修改时间），以及解出来的像素。
///
/// 记号一起带回来是必要的：解码要几百毫秒，这期间玩家可能又换了一张，
/// 回来时得能认出自己解的是不是当前这张。
type WallpaperResult = (String, Result<egui::ColorImage, String>);

/// 后台取回一个模组图标：项目 id 与那张图（解码好的，失败时带着原因）。
/// `bool` 是「这张脸属于管理页那一列吗」：两个页面各有一份缓存，
/// 结果回来得分清往哪边放。
type IconResult = (bool, String, Result<icons::Decoded, String>);

/// 后台认模组项目的回信：认出来的那些（路径 → 项目），以及这一趟问过的全部。
///
/// 全都要带回来：认不出来的得记成「问过了、没有」，否则下次进管理页还会
/// 为它们重新算一遍指纹。
type SlugResult = (Vec<(std::path::PathBuf, aicraft_core::modslug::Project)>, Vec<aicraft_core::modslug::Ask>);
/// 后台挑 Java 的结果。
///
/// 三层套娃：外层是「对话框本身成不成」（起不来 PowerShell 之类），
/// 中层是「玩家取消了没有」，内层是「这个文件是不是能用的 Java」。
/// 三种失败给玩家的说法完全不同，所以一路分明地传回来。
type JavaPick = Result<Option<Result<aicraft_core::java::JavaRuntime, String>>, String>;

/// 后台搜 Modrinth 回传的一条结果：命中的模组与总数。
type ModSearchRx = Receiver<Result<(Vec<aicraft_core::modrinth::ModHit>, u64), String>>;

/// 升级对话框要的加载器版本：(种类, 目标游戏版本, 结果)。
///
/// 单独一条通道，不走全局 `busy`：玩家刚点完版本，下一页的下拉框正在准备，
/// 这时候把 `busy` 占住，底部那颗「下一步」会跟着灰几秒 —— 像是点坏了。
type UpgradeVersionsRx = Receiver<(
    aicraft_core::loader::LoaderKind,
    String,
    Result<Vec<aicraft_core::loader::LoaderVersion>, String>,
)>;

/// 详情页后台线程回传的两类结果（详情的、版本列表的）。
enum DetailMsg {
    // 详情结构有十几个字段，塞进枚举里会让每个 `DetailMsg` 都按它的大小走；
    // 装箱之后枚举本身只有一个指针那么大。
    Info(Box<Result<aicraft_core::modrinth::ModDetail, String>>),
    Versions(Result<Vec<aicraft_core::modrinth::ModVersion>, String>),
    /// 前置的名字回来了（`(项目 id, 项目信息)`），外加目标实例里已经有的那些模组名。
    ///
    /// 名字要单独发一次批量请求：版本接口只给项目 id，界面上写一串
    /// `AANobbMI` 玩家认不出是什么。
    Deps(Vec<(String, aicraft_core::modrinth::ModHit)>, Vec<String>),
}

/// 服务端那边一条后台结果。
enum ServerMsg {
    /// 某个 (核心, 游戏版本) 的加载器版本列表
    Loaders {
        core: CoreKind,
        mc_version: String,
        list: Vec<String>,
    },
    LoaderFailed(String),
    /// 装的过程中换一句说明（说不清进度的阶段）
    Stage(String),
    /// 正在下载：已下 / 一共（0 表示不知道总量）
    Bytes { got: u64, total: u64 },
    /// 预置安装器依赖的库：已下 / 一共（其实是这两数，但只有文件数）
    Libraries { done: u64, total: u64 },
    /// 装完了（失败时带原因）
    Created(Box<Result<Server, String>>),
    /// 探完本机的 Python / MCDR
    ///
    /// `manage` 说明这份结果是管理页要的、不是新建流程要的 —— 两边可能
    /// 同时开着（流程盖在管理页上），写错地方就会串味。
    Env {
        manage: bool,
        env: aicraft_core::mcdr::Env,
    },
    /// 问到了 PyPI 上 MCDR 的最新版本（或者没问到）
    McdrUpdate {
        manage: bool,
        result: Result<String, String>,
    },
}

struct App {
    /// 当前页面：主页只放启动，其余功能都在另外两页
    page: Page,
    /// 上一帧画的是哪一页，用来判断「这一帧是不是刚换页」。
    ///
    /// 在这里比对，而不是在每个 `self.page = …` 旁边各记一次：换页入口
    /// 有七八处，漏掉一个，那一页就会突然不淡入了。
    fade_mark: Page,
    /// 本次淡入的起始时刻；播完置回 None。
    fade_start: Option<theme::Clock>,
    /// 这次淡入要不要连侧栏一起淡。
    ///
    /// 换页时只有正文换，侧栏留在原地不动（动了视线会跟着晃）；但
    /// 从管理页、账户页退回主界面时整块主界面是「重新出现」，只淡正文的话，
    /// 侧栏会「啪」地先站好，看着像两截拼起来的。所以那一次要整块淡。
    fade_whole: bool,
    /// 这一帧的启动入场进度（0..1），算一次给首页两块共用；演完了就是 None。
    ///
    /// 版本卡片与右下按钮都画在首页的同一个 `Ui` 里，但各要一份进度；
    /// 进度得在 `ui()` 开头算一次存在这儿，不然每块各读一次时间戳，
    /// 第一块算完就把 `intro_at` 清掉了。侧栏的启动滑入另记一份，见 `side_nav`。
    intro_now: Option<f32>,
    /// 启动入场（版本卡片 / 右下按钮一起弹出）的起始时刻；播完置回 None。
    ///
    /// 只在启动那一次播：换页、刷新都不重来 —— 这是窗口的固定骨架，
    /// 每次操作都飞一遍会变成干扰。
    intro_at: Option<theme::Clock>,
    /// 主界面侧栏的动效：启动那一次的弹出滑入（和 `intro_at` 同时起跑），
    /// 以及被整页盖住后重新出现时的宽度 + 文字过渡。见 [`SidebarMotion`]。
    side_nav: SidebarMotion,
    /// 版本列表开始「逐行进场」的时刻；播完置回 None。
    ///
    /// 和 fade_start 分开记：换页淡入是整块正文的事，而逐行进场只跟
    /// 「列表什么时候换了一批」有关——刷新列表时页面没换，也要重播。
    rows_reveal_at: Option<theme::Clock>,
    /// 目录列表页各行开始依次进场的时刻；播完置回 None。
    ///
    /// 单独记一份，不复用 rows_reveal_at：那一个是版本列表的，
    /// 刷新版本时会被 rescan 重设，跟「目录列表换了一批行」不是一件事。
    dirs_reveal_at: Option<theme::Clock>,
    /// 页头（标题，或整张页头卡片）开始从上往下落的时刻；播完置回 None。
    ///
    /// 和 rows_reveal_at 一起起跑：页头先落位，下面的列表再依次跟上。
    head_drop_at: Option<theme::Clock>,
    /// 设置页各小节开始依次进场的时刻；播完置回 None。
    ///
    /// 和版本管理、资源下载同一套节奏：页头先落位，几节再按队列浮上来。
    /// 单独记一份，不复用 rows_reveal_at —— 那一个是版本列表的，刷新版本时
    /// 会被 rescan 重设，跟「换到设置页」不是一件事。
    settings_reveal_at: Option<theme::Clock>,
    /// 个性化页各小节开始依次进场的时刻；播完置回 None。
    ///
    /// 同样单独记：它和设置页是两个页面，各有各的起跑时刻。
    personalize_reveal_at: Option<theme::Clock>,
    /// 账户页页头开始从右侧滑进来的时刻；播完置回 None。
    ///
    /// 账户页不是 `Page` 里的一页（它整块盖在正文上），换页那套
    /// 时间戳轮不到它，只好单独记一份。
    account_slide_at: Option<theme::Clock>,
    /// 账户页各张卡片开始依次进场的时刻；播完置回 None。
    ///
    /// 和 `account_slide_at` 分开：换分区时页头不动，只重播这一批卡片。
    account_reveal_at: Option<theme::Clock>,
    /// 账户页左栏的形变：进页 146→178、文字淡入；退场从当前形态收到 146、
    /// 文字淡出（由 `account_closing` 定方向，见 [`account_nav_step`]）。
    account_nav: theme::NavTween,
    /// 账户页正在退场：左栏收到 146、文字淡出，收完才真的收起来。
    ///
    /// 少了这一小段，点「返回」会「啪」一下消失，宽度与淡出动画根本没机会播。
    account_closing: bool,
    /// 账户页该收了：下一帧开头才真的把 `account_open` 关掉。
    ///
    /// 不能当场关 —— 收尾那一帧账户页已经画过了，父 `Ui` 的光标被它推到了
    /// 内容底部；这时候同帧再画导航栏和中央面板，拿到的是贴着窗口底边的
    /// 零高度矩形，首页几个元素会被摆到窗口外面一帧，看起来就是「弹一下」。
    account_close_due: bool,

    game_dir: String,
    versions: Vec<VersionEntry>,
    selected: Option<usize>,
    busy: Option<String>,
    /// 主界面日志的显示阈值（比它更啰嗦的等级不画出来）
    log_view: Level,
    /// 离线账户的名字。空串 = 还没配置过（旧版本会给个 "Steve"，那是
    /// 替玩家做了决定，现在留白，让标题栏那个按钮自己说「未配置」）。
    username: String,
    /// 「账户」页开着没有（开着时整页盖住主界面）
    /// 游戏已经起来了、启动器该按设置退出去了。真正关窗口要在 ui() 里发命令。
    close_after_launch: bool,
    account_open: bool,
    /// 待确认删除的账号：UUID 与名字。Some 时弹出确认框。
    pending_account_remove: Option<(String, String)>,
    /// 账户页里当前看的分区
    account_section: AccountSection,
    /// 离线名字的草稿：点「保存」才写回 `username`
    account_draft: String,
    /// 第三方登录表单：认证服务器地址、账号、密码
    third_root: String,
    third_user: String,
    third_pass: String,
    /// 第三方登录失败的那句话
    third_error: Option<String>,
    /// 后台续期的进度。一次只跑一个线程，按顺序往回送。
    ///
    /// 不走 `spawn_task`：那个会占住全局 `busy` 并弹下载进度条，而续期
    /// 就是两三个 HTTPS 往返——拿进度条盖住整个界面反而吓人。
    refresh_rx: Option<std::sync::mpsc::Receiver<RefreshResult>>,
    /// 正在续期的是哪一个账号。卡片靠它在那儿转圈：`refresh_rx` 只说
    /// 「有一轮在跑」，说不出是列表里哪一张 —— 转圈转错了卡片比不转更糟。
    refresh_uuid: Option<String>,
    /// 这一轮续期是「令牌过期了，修好它」：续完之后还要把档案重读一遍。
    /// 平时那颗「刷新登录状态」只续期，不动档案。
    renew_then_load: bool,
    /// 续期失败的那句话，显示在账号列表顶部
    refresh_error: Option<String>,
    /// 账号文件读不开时的说明（含备份路径），显示在账号列表顶部。
    ///
    /// 跟 `refresh_error` 分开：那条是「网络/令牌」的事，刷新成功就该消失；
    /// 这条是「磁盘上的文件坏了」，得一直留着提醒玩家别再覆盖。
    store_warning: Option<String>,
    /// 磁盘上的账号列表（多份离线名字、多份正版、多份第三方都在这儿）。
    ///
    /// 缓存一份而不是每帧读文件：左栏要按它画列表，而 egui 每帧都会重绘。
    accounts: AccountStore,
    /// 皮肤头像纹理：账号 UUID → 32×32 的那张脸。
    ///
    /// 离线名字没有皮肤，不会进这张表；界面那边查不到就画首字母。
    skin_tex: std::collections::HashMap<String, egui::TextureHandle>,
    /// 后台取头像的进度。一次只跑一个线程，按顺序把结果送回来。
    skin_rx: Option<std::sync::mpsc::Receiver<SkinResult>>,
    /// 后台下模组图标的进度。一次只开一个线程，按顺序往回送。
    icon_rx: Option<std::sync::mpsc::Receiver<IconResult>>,
    /// 后台按文件指纹认模组是哪个 Modrinth 项目的进度。
    ///
    /// 跟图标那套分开：这边要读完每一个 jar 才算得出指纹（几百个模组就是
    /// 好几秒），得跑在独立的线程上，也不能跟取图标抢同一条队列。
    slug_rx: Option<std::sync::mpsc::Receiver<SlugResult>>,
    /// 已经发过请求的 UUID（不管成没成）。
    ///
    /// 没有这个集合的话，取失败的头像会在每一帧被重新排进队列，
    /// 玩家看到的就是一直在敲网络、日志一直刷。
    skin_tried: std::collections::HashSet<String>,
    /// 账户页里那些展开卡片的状态（皮肤档案、披风列表、联网排队）。
    ///
    /// 和头像那套分开：头像只要 32×32 一张脸，这里要整张皮肤和整份披风表，
    /// 而且只在卡片展开时才去取。
    wardrobe: wardrobe::State,
    /// 「离线账户」页的离线皮肤面板（草稿、预览、后台取图）。
    offline_skin: offline_skin_ui::Panel,
    /// 「已保存账户」页离线卡片展开区里内嵌的离线皮肤面板。
    ///
    /// 单独一个实例：和「离线账户」页的草稿各管各的，切页、换卡片都不串台；
    /// 后台取图结果由 `poll` 每帧一并收回，选图结果由 `pick_offline_skin` 按
    /// 来源面板喂回。
    offline_card_skin: offline_skin_ui::Panel,
    /// 通用设置（版本下载源、并发、下载限速、内存、JVM 参数、Java 路径）
    settings: Settings,
    /// 版本页里等待二次确认的删除目标
    /// 正在等用户确认删除的版本名（弹窗的开关，不是「已经删了」）
    pending_remove: Option<String>,
    /// 校验完发现缺失，等用户确认要不要补全：(版本名, 问题数)
    verify_prompt: Option<(String, usize)>,
    /// 「恢复默认设置」的二次确认开关
    reset_confirm: bool,
    /// 下载落点上已经有同名文件，等玩家回答要不要替换。
    pending_replace: Option<ReplaceAsk>,
    /// 「管理」页：Some 就说明现在整页盖住了主界面
    manage: Option<manage::State>,
    /// 管理页里模组那一列的图标（从 jar 里挖出来的那张）。
    ///
    /// 和资源下载页的 `resources.icons` 分开存：两边的键域不同（那边是
    /// Modrinth 项目 id，这边是本地路径），混在一起只会互相覆盖。
    manage_icons: icons::Cache,
    /// 模组「检查更新 / 更新下载」的悬浮任务窗口（检查与下载共用一套外观、
    /// 最小化徽标与取消）。挂在 App 上而不是管理页上：切分栏不重置状态。
    update_tasks: update_task::TaskController,
    /// 模组下载（资源下载页点「下载」→「模组下载」任务窗口）的排队与派发状态。
    mod_downloads: ModDownloadBoard,
    /// 模组下载当前这一个文件的线程通道（一次只跑一个文件；进度 / 结束消息从这里回来）。
    mod_download_rx: Option<Receiver<TaskMsg>>,
    /// 启动/校验时发现父版本不在盘上：(实例名, 缺的那个版本号)。
    ///
    /// 只在界面里问一句「要不要现在装上」，不自动替人下几百 MB。
    parent_prompt: Option<(String, String)>,
    /// 启动失败后读日志得出的原因：Some 就开着那张「为什么没起来」。
    ///
    /// 只在进程已经退出、且日志里确实有话说时才亮；正常退出一直是 None。
    launch_issue: Option<aicraft_core::modissue::Issue>,
    /// 这一张弹窗的「复制详情」是不是刚按过（按钮上要显示「已复制」）。
    launch_issue_copied: bool,
    /// 那张弹窗背后磨糊的整屏，和启动弹窗用的是同一套。
    ///
    /// 单开一份而不是共用 `launch_view.veil`：启动失败时 `launch_view` 已经
    /// 收掉了，而且这张弹窗要抓的是「玩家当时看到的首页」。
    issue_veil: launchview::Veil,
    /// 启动失败弹窗「弹出来」播到哪儿了：外层 None = 还没问过，
    /// 内层 None = 这一轮已经演完。
    ///
    /// 不跟弹窗本体一起出生：糊底要等一帧才抓到，卡片也是那一帧才第一次画
    /// 出来。要是从「决定弹窗」的那一刻起算，动画会在还没画出来时就播完了。
    ///
    /// 「演完了」必须留下来：抹成外层 None 的话，下一帧再问就等于重新计时，
    /// 弹窗会被一遍遍重播。
    issue_pop_at: Option<Option<theme::Clock>>,
    /// 启动时发现缺某个主版本的 Java：Some 就开着那张「要不要下载」的弹窗。
    java_prompt: Option<JavaPrompt>,
    /// 装好的 Java 在等下一次启动时被用上：(实例名, 主版本)
    java_retry: Option<(String, u32)>,
    /// 玩家在「Java 版本不对」那张卡片上点了「仍然用它启动」：(实例名)
    ///
    /// 存实例名是为了只放行这一次启动 —— 换一个版本启动不该沾光。
    java_override: Option<String>,
    /// 正在换加载器时记下（实例名, 目标版本），换完要刷新管理页
    manage_switch: Option<(String, String)>,
    /// 版本升级刚跑完的那份报告：Some 就一直开着「结果」弹窗，等人关掉。
    upgrade_done: Option<aicraft_core::upgrade::UpgradeReport>,
    rx: Option<Receiver<TaskMsg>>,
    /// 拉官方清单的后台结果：Ok 是版本列表，Err 是失败原因。
    ///
    /// 单独一条通道，不走 `rx`：见 `start_fetch_manifest` 上的说明。
    manifest_rx: Option<Receiver<Result<Vec<versions::Entry>, String>>>,
    /// 「资源下载」页的搜索请求：单独一条通道，和拉官方清单互不干扰。
    ///
    /// 搜索是玩家会连点的事（换筛选、翻页），塞进全局 `busy` 会让
    /// 「启动游戏」按钮跟着变灰——那是两件事。
    modrinth_rx: Option<ModSearchRx>,
    /// 升级对话框的加载器版本清单：同样单独一条通道，不占 `busy`。
    upgrade_versions_rx: Option<UpgradeVersionsRx>,
    /// 详情页的两路请求（详情 + 版本列表）
    detail_rx: Option<Receiver<DetailMsg>>,
    /// 「资源下载」页的界面状态
    resources: resources::State,
    /// 从管理页点「下载模组」绕去资源页之前，暂存的「管理页关闭后该回哪一页」。
    ///
    /// 与 `resources.came_from` 成对：资源页点返回、重建管理页时一次性取走；
    /// 正常进资源页、直接打开管理页时清掉。见 [`ResourcesDetour`]。
    resources_detour: ResourcesDetour,
    /// 整合包拖拽 / 导入确认的界面状态
    pack: packui::State,
    /// 后台读整合包清单的那条通道
    pack_rx: Option<Receiver<(PathBuf, Result<aicraft_core::modpack::PackManifest, String>)>>,
    /// 本机 Java 探测的后台状态（首次进设置页要几秒，不能在绘制里做）
    java_scan: settings::JavaScan,
    /// 「拓展功能 → 服务端管理」的界面状态
    servers: serverui::State,
    /// 正在装服务端时那条通道（和 `rx` 分开：装服务端不该锁住整个启动器）
    server_rx: Option<Receiver<ServerMsg>>,
    /// 拉官方正式版清单给「新建服务端」的下拉用（一次就够）
    server_versions: Vec<String>,
    server_versions_loading: bool,
    last_scan_ms: u128,
    /// 当前下载进度，None 表示不在下载
    download_progress: Option<(usize, usize, u64)>,
    /// 这一次下载的总字节数（资源下载用）。
    ///
    /// 装游戏时总量是「几个文件」，进度条按个数走；模组、数据包、整合包只有
    /// 一个文件，能算的只有字节。Modrinth 的版本条目里带着 size，拿得到就按
    /// 字节画百分比，拿不到就退化成「只报已下载多少」，不假装知道进度。
    download_bytes: Option<u64>,
    /// 进度卡片背后那层磨砂（糊图只铺在卡片那一块）。
    ///
    /// 卡片是半透明白，底下压着页面上的按钮和字；不糊一层的话那些字会
    /// 从卡片里透出来，看着像两层字叠在一起。
    ///
    /// 资源下载那几张卡片已经改成不透明白底，不再用它；装游戏那条路
    /// （下版本、加载器）还在用，所以留着。
    frost: crate::launchview::Veil,
    /// 装游戏那条路（不是资源下载）的取消令牌：点「取消下载」时点掉它，
    /// 工作线程会自己收手。资源下载的取消令牌挂在队列每一份文件上。
    cancel_token: Option<aicraft_core::cancel::CancelToken>,
    /// 「确定要取消吗」那一层确认。
    cancel_confirm: bool,
    /// 已经点了确定取消（界面据此显示「正在停止…」）。
    cancel_requested: bool,
    /// 本次安装新建的实例目录名，取消之后要照着删。
    install_created: Vec<String>,
    /// 资源下载的队列。模组、资源包、光影包、数据包、整合包都从这里走。
    ///
    /// 和上面那一串「单一下载」的字段不是一回事：那些跟着全局 `busy` 走，
    /// 一次只能下一个；队列里每份文件自己一条线程，`busy` 全程是空的，
    /// 于是玩家可以一边下一边接着逛。
    downloads: queue::Queue,
    /// 下载速度（字节/秒），由两次进度事件之间的差算出来。
    /// 加载器阶段那句「说不清进度」的说明；为 Some 时进度条改成来回滚动
    loader_phase: Option<String>,
    /// 启动游戏走到第几步了：(第几步, 共几步, 说明)。
    ///
    /// 读清单、挑 Java、拼参数、解压 natives、起进程、等窗口——这几步都有确定的
    /// 先后，能算出比例，所以给一条真进度条，而不是又一个转圈。
    launch_phase: Option<(usize, usize, String)>,
    /// 这次启动的游戏进程 pid。等窗口、安排重开都靠它。
    launching_pid: Option<u32>,
    /// 这次启动要摆在弹窗上的一句提醒（见 `TaskMsg::LaunchWarning`）。
    ///
    /// 和 `launch_phase` 同生共死：窗口一出来两者一起收掉。
    launch_warning: Option<String>,
    /// 启动时那张「节点进度」弹窗。有它 = 正在启动。
    ///
    /// 和 `busy` 分开记：下载、安装也占着 `busy`，但只有启动要把整屏糊掉。
    launch_view: Option<launchview::Launch>,
    /// 换主题色那一下的水花；`None` 状态下什么都不画。
    ripple: ripple::Ripple,
    /// 顶栏透明开关那一下的擦除。
    wipe: wipe::Wipe,
    speed_bps: f64,
    last_tick_at: Option<std::time::Instant>,
    last_tick_bytes: u64,
    /// 官方清单里可安装的版本 + 版本管理窗口的状态
    version_mgr: versions::State,
    /// 装版本的向导（选原版 → 起名 → 选加载器）；None 表示没在向导里
    wizard: Option<wizard::Wizard>,
    /// 已登录的正版账号；None 表示离线模式
    account: Option<Account>,
    /// 登录对话框
    login: Option<LoginState>,
    /// 文件夹选择框的后台结果通道：Ok(Some(路径)) 选中、Ok(None) 取消
    folder_rx: Option<Receiver<Result<Option<PathBuf>, String>>>,
    /// 同一个选择框，但这次是给服务端挑目录。
    ///
    /// 和 `folder_rx` 分开而不是加个字段区分：两者都是「开一个对话框、
    /// 回一个路径」，共用一个通道的话，回调里还得再判断这次点的是谁——
    /// 而对话框可能同时只开一个，多一个字段就少一处歧义。
    server_folder_rx: Option<Receiver<Result<Option<PathBuf>, String>>>,
    /// 后台挑 Java 的结果。
    java_rx: Option<Receiver<JavaPick>>,
    /// 「另存为」对话框的后台结果通道
    export_rx: Option<Receiver<Result<Option<PathBuf>, String>>>,
    /// 正在导出的整合包：挑好保存位置之后要接着打包，这些参数得留着。
    export_pack: Option<ExportJob>,
    /// 首页版本菜单是否被点开了（悬停是临时的，点一下才钉住）
    version_menu_open: bool,
    /// 上一帧版本菜单占的矩形：指针移进去时要继续算「开着」
    version_menu_rect: Option<egui::Rect>,
    mirror_probe_rx: Option<std::sync::mpsc::Receiver<()>>,
    /// 窗口底下那张背景图
    wallpaper: wallpaper::Wallpaper,
    /// 后台解背景图的结果通道
    wallpaper_rx: Option<Receiver<WallpaperResult>>,
    /// 挑图失败时那句提示，下次挑成功就清掉
    wallpaper_note: Option<String>,
}

impl App {
    fn new(ctx: &egui::Context) -> Self {
        logging::init(Some(log_file_path()));
        let settings = Settings::load_or_default(&settings_path());
        // 样式得等读到设置再装：主题色存在设置里，而 `theme::install`
        // 是唯一给全局样式定调的地方，早一步装就只能是默认色。
        theme::install(ctx, settings.theme_color);
        theme::set_alphas(settings.ui_alphas);
        theme::set_transparent_titlebar(settings.transparent_titlebar);
        theme::set_animations(settings.animate_ui);
        logging::debug(format!(
            "数据目录：{}",
            aicraft_core::settings::data_dir().display()
        ));
        logging::info(format!(
            "账号目录：{}",
            aicraft_core::settings::accounts_dir().display()
        ));
        // 设置文件里记着玩家手工挑过的 Java 路径，交给扫描线程一起探一遍，
        // 不然每次重启都得重新「添加 Java 路径」。
        let mut java_scan = settings::JavaScan::default();
        java_scan.seed(&settings.java_paths);
        java_scan.set_game_dir(std::path::Path::new(&initial_game_dir(&settings)));
        let mut app = App {
            page: Page::Home,
            fade_mark: Page::Home,
            intro_now: None,
            intro_at: Some(theme::Clock::new()),
            side_nav: SidebarMotion::at_startup(),
            rows_reveal_at: None,
            dirs_reveal_at: None,
            head_drop_at: None,
            settings_reveal_at: None,
            personalize_reveal_at: None,
            account_slide_at: None,
            account_reveal_at: None,
            account_nav: theme::NavTween::settled(theme::NavShape::new(ACCOUNT_NAV_W, 1.0)),
            account_closing: false,
            account_close_due: false,
            fade_start: None,
            fade_whole: false,
            game_dir: initial_game_dir(&settings),
            versions: Vec::new(),
            selected: None,
            busy: None,
            log_view: Level::Info,
            username: initial_username(&settings),
            close_after_launch: false,
            account_open: false,
            pending_account_remove: None,
            account_section: AccountSection::List,
            account_draft: initial_username(&settings),
            third_root: String::new(),
            third_user: String::new(),
            third_pass: String::new(),
            third_error: None,
            refresh_rx: None,
            refresh_uuid: None,
            renew_then_load: false,
            refresh_error: None,
            store_warning: None,
            accounts: AccountStore::default(),
            skin_tex: std::collections::HashMap::new(),
            skin_rx: None,
            skin_tried: std::collections::HashSet::new(),
            wardrobe: wardrobe::State::new(),
            offline_skin: offline_skin_ui::Panel::new(),
            offline_card_skin: offline_skin_ui::Panel::new(),
            icon_rx: None,
            slug_rx: None,
            settings,
            pending_remove: None,
            verify_prompt: None,
            reset_confirm: false,
            pending_replace: None,
            parent_prompt: None,
            launch_issue: None,
            launch_issue_copied: false,
            issue_veil: launchview::Veil::new(),
            // 还没弹过任何一张：要等 TaskMsg::LaunchIssue 把它拨回「还没问过」。
            issue_pop_at: Some(None),
            java_prompt: None,
            java_retry: None,
            java_override: None,
            manage: None,
            manage_icons: icons::Cache::default(),
            update_tasks: update_task::TaskController::default(),
            mod_downloads: ModDownloadBoard::default(),
            mod_download_rx: None,
            manage_switch: None,
            rx: None,
            manifest_rx: None,
            modrinth_rx: None,
            upgrade_versions_rx: None,
            detail_rx: None,
            resources: resources::State::default(),
            resources_detour: ResourcesDetour::default(),
            pack: packui::State::default(),
            pack_rx: None,
            java_scan,
            servers: serverui::State::default(),
            server_rx: None,
            server_versions: Vec::new(),
            server_versions_loading: false,
            last_scan_ms: 0,
            download_progress: None,
            download_bytes: None,
            frost: crate::launchview::Veil::new(),
            cancel_token: None,
            cancel_confirm: false,
            cancel_requested: false,
            upgrade_done: None,
            install_created: Vec::new(),
            downloads: queue::Queue::new(),
            loader_phase: None,
            launch_phase: None,
            launch_warning: None,
            launching_pid: None,
            launch_view: None,
            ripple: ripple::Ripple::default(),
            wipe: wipe::Wipe::default(),
            speed_bps: 0.0,
            last_tick_at: None,
            last_tick_bytes: 0,
            version_mgr: versions::State::default(),
            wizard: None,
            account: None,
            login: None,
            folder_rx: None,
            server_folder_rx: None,
            java_rx: None,
            export_rx: None,
            export_pack: None,
            version_menu_open: false,
            version_menu_rect: None,
            mirror_probe_rx: None,
            wallpaper: wallpaper::Wallpaper::default(),
            wallpaper_rx: None,
            wallpaper_note: None,
        };
        // 被看门狗拉回来的这一趟，先看上一局的结局。
        //
        // 默认设置是「关掉启动器、游戏结束后拉回来」：窗口出现的那一瞬启动器
        // 就退场了，游戏之后怎么结束的没人看着。于是启动前把「这一局跑在哪儿」
        // 写进一张纸条，看门狗重开启动器时带 --after-game 回来，在这里读一次、
        // 撕掉，崩了就弹那张早就做好的弹窗 —— 玩家看到的才是「游戏崩了，为什么」，
        // 而不是一个什么都不说的新窗口。
        if after_game_flag(std::env::args().skip(1))
            && let Some(pending) = aicraft_core::modissue::take_pending()
            && pending.is_fresh()
            && let Some(issue) = aicraft_core::modissue::verdict(&pending.run_dir, pending.started_at())
        {
            logging::warn(format!("上一局没走完关停流程：{}", issue.summary()));
            app.launch_issue = Some(issue);
            // 从「还没演过」开始计：这一张是要真弹出来的，不是收尾用的。
            app.issue_pop_at = None;
        }
        // 调试用：AICRAFT_MANAGE=<实例名> 时启动就直接进那一份的管理页；
        // 再加 AICRAFT_UPGRADE=1 就把版本升级对话框一起摊开（截图/排查方便）。
        if let Ok(instance) = std::env::var("AICRAFT_MANAGE")
            && !instance.trim().is_empty()
        {
            app.open_manage_from(instance.trim(), false);
            // AICRAFT_MANAGE_SECTION=mods|packs|shaders|saves|backups|game 直接翻到那一栏。
            // 模拟点击在 egui 上不可靠，看别的栏只能靠这个口子。
            if let Ok(want) = std::env::var("AICRAFT_MANAGE_SECTION")
                && let Some(state) = app.manage.as_mut()
            {
                state.section = match want.trim() {
                    "game" => manage::Section::Game,
                    "mods" => manage::Section::Mods,
                    "packs" => manage::Section::ResourcePacks,
                    "shaders" => manage::Section::ShaderPacks,
                    "saves" => manage::Section::Saves,
                    "backups" => manage::Section::Backups,
                    _ => manage::Section::Loader,
                };
            }
            if std::env::var("AICRAFT_UPGRADE").is_ok() {
                let game_dir = PathBuf::from(&app.game_dir);
                // AICRAFT_UPGRADE_STEP=<n> 直接翻到第 n 页（0 起），截图用。
                let step = std::env::var("AICRAFT_UPGRADE_STEP")
                    .ok()
                    .and_then(|n| n.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if let Some(state) = app.manage.as_mut() {
                    state.start_upgrade(&game_dir);
                    if let Some(draft) = state.upgrade.as_mut() {
                        // AICRAFT_UPGRADE_TARGET=1.21.1 顺带把目标版本也选上，
                        // 好让最后一页的「开始升级」是亮的。
                        if let Ok(target) = std::env::var("AICRAFT_UPGRADE_TARGET") {
                            draft.target = target.trim().to_string();
                        }
                        // AICRAFT_UPGRADE_SNAPSHOTS=1 打开「显示快照版本」；
                        // AICRAFT_UPGRADE_VANILLA=1 打开「不安装加载器」。截图用。
                        if std::env::var("AICRAFT_UPGRADE_SNAPSHOTS").is_ok() {
                            draft.snapshots = true;
                        }
                        if std::env::var("AICRAFT_UPGRADE_VANILLA").is_ok() {
                            draft.vanilla = true;
                            draft.kind = None;
                        }
                        draft.step = step.min(manage::UPGRADE_STEPS - 1);
                    }
                }
            }
            // AICRAFT_TOGGLE_MOD=<文件名片段>：直接把第一个名字里含这个片段的模组
            // 启用/停用一次。模拟点击在 egui 上不可靠，验开关只能靠这个口子。
            if let Ok(want) = std::env::var("AICRAFT_TOGGLE_MOD")
                && !want.trim().is_empty()
                && let Some(state) = app.manage.as_ref()
                && let Some(item) = state
                    .mods
                    .iter()
                    .find(|item| item.name.contains(want.trim()))
            {
                let path = item.path.clone();
                let enabled = aicraft_core::instance::is_disabled(&path);
                app.handle_manage(manage::Action::ToggleMod { path, enabled });
            }
            // AICRAFT_UPDATE_CHECK=1：进页面就直接问一遍 Modrinth 有没有新版。
            // 模拟点击在 egui 上不可靠，验「更新」图标与勾选表只能靠这个口子。
            if std::env::var("AICRAFT_UPDATE_CHECK").is_ok() {
                if let Some(state) = app.manage.as_mut() {
                    state.section = manage::Section::Mods;
                }
                app.start_check_updates();
            }
            // AICRAFT_MOD_INFO=<文件名片段>：画到那一行时把信息气泡摊开。
            // 模拟点击在 egui 上不可靠，验气泡只能靠这个口子。
            if let Ok(want) = std::env::var("AICRAFT_MOD_INFO")
                && !want.trim().is_empty()
                && let Some(state) = app.manage.as_mut()
            {
                state.info_ask = Some(want.trim().to_string());
            }
            // AICRAFT_UPGRADE_GO=1：不进对话框，直接按当前草稿开始升级。
            // 模拟点击在 egui 上不可靠，实机跑一遍只能靠这个口子。
            if std::env::var("AICRAFT_UPGRADE_GO").is_ok() {
                let ask = app.manage.as_ref().and_then(|state| {
                    let draft = state.upgrade.as_ref()?;
                    Some(manage::UpgradeAsk {
                        instance: state.version.clone(),
                        to_game_version: draft.target.trim().to_string(),
                        loader_kind: draft.kind,
                        loader_version: Some(draft.loader_version.trim().to_string())
                            .filter(|version| !version.is_empty()),
                        picks: draft.ticked.clone(),
                        vanilla_only: draft.vanilla,
                    })
                });
                if let Some(ask) = ask {
                    if let Some(state) = app.manage.as_mut() {
                        state.upgrade = None;
                    }
                    app.handle_manage(manage::Action::Upgrade(Box::new(ask)));
                }
            }
        }
        // 调试用：AICRAFT_PAGE=dirs|versions|download|resources|servers|settings 时启动就停在那页（截图/排查方便）
        if let Ok(page) = std::env::var("AICRAFT_PAGE") {
            app.page = match page.as_str() {
                "dirs" => Page::Dirs,
                "versions" => Page::Versions,
                "download" => Page::Download,
                "resources" => Page::Resources,
                "settings" => Page::Settings,
                "personalize" => Page::Personalize,
                "servers" => Page::Servers,
                _ => Page::Home,
            };
            if app.page == Page::Servers {
                // 直接落在这一页时也要走一遍真正的入口，否则列表与版本清单都是空的。
                app.open_servers();
            }
        }

        // 调试用：AICRAFT_PROGRESS=<已下载>/<总量> 直接把底部那条下载面板摊开，
        // 不发真请求。这台机器上点不动鼠标，核对面板长相只能靠它。
        if let Ok(want) = std::env::var("AICRAFT_PROGRESS") {
            let (done, total) = want
                .split_once('/')
                .map(|(a, b)| (a.trim().parse::<u64>().ok(), b.trim().parse::<u64>().ok()))
                .unwrap_or((None, None));
            app.busy = Some("正在下载模组 sodium-fabric-0.6.13.jar".to_string());
            app.download_bytes = total.filter(|n| *n > 0);
            app.download_progress = Some((0, 0, done.unwrap_or(0)));
            app.speed_bps = 1.8 * 1024.0 * 1024.0;
        }

        // 调试用：AICRAFT_QUEUE=<几个> 往下载队列里摆几份假的（前两个假装正在下），
        // 不开真线程。这台机器点不动鼠标，队列卡片长什么样只能靠它摆出来截。
        if let Ok(want) = std::env::var("AICRAFT_QUEUE") {
            let count = want.trim().parse::<usize>().unwrap_or(3);
            app.downloads.demo(count);
            if std::env::var("AICRAFT_QUEUE_FOLD").is_ok_and(|v| !v.trim().is_empty()) {
                app.downloads.collapsed = true;
            }
        }

        // 调试用：AICRAFT_REPLACE=1 直接摆出「这个文件已经装过了」那张弹窗，
        // 不真的去查盘。这台机器点不动鼠标，弹窗长相只能靠它摆出来截。
        if std::env::var("AICRAFT_REPLACE").is_ok_and(|v| !v.trim().is_empty()) {
            let target = app
                .selected_version()
                .map(|entry| entry.name.clone())
                .unwrap_or_else(|| "1.20.1-Fabric".to_string());
            // 落点照真盘算：这样这张截图同时验证了 `existing_file` 真的认得出
            // 盘上那份 `[钠]…jar`，而不是摆了一个手写的名字。
            let file = aicraft_core::modrinth::ModFile {
                version_number: "0.6.13".to_string(),
                url: "https://example.invalid/sodium.jar".to_string(),
                filename: "sodium-fabric-0.5.13+mc1.20.1.jar".to_string(),
                sha1: None,
                size: Some(3_402_112),
            };
            let dir = aicraft_core::modrinth::mods_dir(&PathBuf::from(&app.game_dir), &target);
            let dest = dir.join(&file.filename);
            if let Some(existing) = existing_file(&dest) {
                let old_path = dir.join(&existing);
                app.pending_replace = Some(ReplaceAsk {
                    existing,
                    old_path,
                    dest,
                    want: queue::Request::new(file, ProjectKind::Mod).into_instance(&target),
                });
            }
        }

        // 调试用：AICRAFT_WARDROBE=expired 直接把「已保存账户」页摊开，
        // 给第一张卡摆一句「登录已过期」的红字。这台机器点不动鼠标，
        // 那颗按钮改名成什么样、错误行还剩几颗键，只能靠它摆出来截。
        if let Ok(want) = std::env::var("AICRAFT_WARDROBE") {
            let want = want.trim().to_string();
            if !want.is_empty() {
                app.open_account();
                // 账号列表这会儿还没读盘（正常流程是进页面时才读），先自己读一份。
                app.accounts = AccountStore::load_or_default(&store::default_path());
                let pick = app
                    .accounts
                    .accounts
                    .iter()
                    .find(|a| a.can_refresh())
                    .cloned();
                if let Some(picked) = pick {
                    app.wardrobe.expand(&picked.uuid);
                    let room = app.wardrobe.room(&picked.uuid);
                    if want == "failed" {
                        // 非过期类的失败：这颗按钮该是「重试」（只重读）。
                        room.error = Some("获取账号资料时连接中断，请点击重试".to_string());
                    } else if want != "plain" {
                        room.error = Some("登录已过期，请重新登录。".to_string());
                        room.expired = true;
                    }
                }
            }
        }

        // 调试用：AICRAFT_RES_VERSION=<版本号> 直接把版本筛选设成某个值；
        // AICRAFT_RES_TYPING=1 再把下拉换成输入框（看「点版本号改字」那一格的样子）。
        // 这台机器点不动鼠标，筛选排面只能靠这两个口子摆出来截。
        if let Ok(want) = std::env::var("AICRAFT_RES_VERSION")
            && !want.trim().is_empty()
        {
            app.resources.game_version = Some(want.trim().to_string());
        }
        if std::env::var("AICRAFT_RES_TYPING").is_ok_and(|v| !v.trim().is_empty()) {
            app.resources.version_typing = true;
            app.resources.version_input = app
                .resources
                .game_version
                .clone()
                .unwrap_or_else(|| "1.20.1".to_string());
        }

        // 调试用：AICRAFT_RES_LOADING=1 让资源页停在「第一批还没回来」的那一刻。
        // 那句「正在获取模组列表…」只在结果空、又正在加载时出现，几秒钟就过去了，
        // 这台机器上抢不到那一帧，只能把状态摆好再截。
        if std::env::var("AICRAFT_RES_LOADING").is_ok_and(|v| !v.trim().is_empty()) {
            app.page = Page::Resources;
            app.resources.loading = true;
            app.resources.loading_at = Some(theme::Clock::new());
            app.resources.hits.clear();
            app.resources.total = 0;
            app.resources.offset = 0;
            app.resources.error = None;
            app.resources.notice = None;
        }

        app.rescan();
        // 调试用：AICRAFT_RES_MOD=<项目 id 或 slug> 直接落进某个模组的详情页。
        // 详情页里那块「需要前置」要等版本列表回来才画得出来，而鼠标点不进
        // 这台机器的窗口，只能开一个口子把它摆到台面上截。
        // 放在 `rescan` 之后：安装目标要从实例列表里挑，早于它就没有实例可挑。
        if let Ok(project) = std::env::var("AICRAFT_RES_MOD")
            && !project.trim().is_empty()
        {
            let project = project.trim().to_string();
            app.page = Page::Resources;
            app.resources.target = app.versions.first().map(|e| e.name.clone());
            app.open_mod_detail_from(project.clone(), project, None);
            // 正文默认收起，这个口子让截图能拍到摊开的样子。
            if std::env::var("AICRAFT_RES_BODY").is_ok_and(|v| !v.trim().is_empty())
                && let Some(view) = app.resources.detail.as_mut()
            {
                view.body_open = true;
            }
        }
        // 调试用：AICRAFT_RES_FROM=<实例名> 把「从管理页点『下载模组』跳过来」
        // 这一趟摆出来 —— 侧栏顶上那行返回键会写成「‹ 管理页」。鼠标点不进
        // 这台机器的窗口，只能开个口子把那一行摆到台面上截。
        if let Ok(instance) = std::env::var("AICRAFT_RES_FROM")
            && !instance.trim().is_empty()
        {
            let instance = instance.trim().to_string();
            let game_dir = PathBuf::from(&app.game_dir);
            let game_version =
                aicraft_core::install::instance_game_version(&game_dir, &instance)
                    .unwrap_or_default();
            let loader = aicraft_core::loader::detect_installed(&game_dir, &instance)
                .map(|(kind, _)| kind);
            app.page = Page::Resources;
            app.resources
                .aim_at_instance(&instance, &game_version, loader);
        }
        // Java 扫描要挨个起 `java -version`（本机实测 4 秒），趁玩家还在看
        // 主页时就开跑；等他要启动时结果早就在了，点「自动选择」也不会
        // 先愣一下再报「缺 Java」。
        app.java_scan.start();
        // 壁纸在第一帧之前就要装好，否则窗口会先亮一块白底再淡进图。
        app.load_wallpaper_now(ctx);

        for msg in take_startup_notes() {
            logging::info(msg);
        }
        app.restore_saved_account();
        app.start_mirror_probe();
        // 内存快照要起一个 PowerShell（约 0.4 秒）。趁玩家还在看主页的时候
        // 就把它焐热，进设置页时 `cached()` 直接有数，不会卡那一帧。
        aicraft_core::meminfo::prefetch();
        aicraft_core::screen::prefetch();

        app
    }

    /// 启动时把上次登录的正版账号找回。
    ///
    /// 令牌过期也不要紧：真正过期是在点「启动」时用 refresh token 续，
    /// 这里只是让界面一打开就显示「正版：名字」而不是假装离线。
    /// 把还没有头像的账号排进后台队列。
    ///
    /// 每帧都会被调用，所以第一件事就是把处理过的挑出去 —— 只有真的缺
    /// 东西时才会开线程；`skin_tried` 让取失败的那些不会每帧重排一遍。
    fn kick_off_skins(&mut self, ctx: &egui::Context) {
        // 头像缓存跟着账号走：换台电脑（或者就在这台机器上删掉启动器目录）
        // 时，不该因为缓存位置变了而重新敲一遍皮肤服务器。
        let data_dir = aicraft_core::settings::accounts_dir();
        let mut wanted: Vec<(String, Option<String>)> = Vec::new();
        for account in &self.accounts.accounts {
            if self.skin_tex.contains_key(&account.uuid) {
                continue;
            }
            if !self.skin_tried.insert(account.uuid.clone()) {
                continue;
            }
            // 离线名字背后没有皮肤服务器，但原版照样有张脸：按 UUID 在
            // Steve 与 Alex 之间挑一张。这一步不联网，直接就能画出来。
            if account.offline {
                // 在「离线账户」页配过离线皮肤的，头像改用那张皮肤裁出来；
                // 没配过或贴图坏了，仍退回按 UUID 挑的 Steve / Alex。
                let head = aicraft_core::offline_skin::load_png(&data_dir, &account.uuid)
                    .and_then(|png| aicraft_core::skin::head_from_skin_png(&png).ok())
                    .unwrap_or_else(|| aicraft_core::skin::default_head(&account.uuid));
                if let Some(texture) = skin_texture(ctx, &account.uuid, &head) {
                    self.skin_tex.insert(account.uuid.clone(), texture);
                }
                continue;
            }
            // 先看磁盘上的缓存：上次取到过就不用再敲一次网络
            match aicraft_core::skin::head_from_cache(&data_dir, &account.uuid) {
                Some(head) => {
                    if let Some(texture) = skin_texture(ctx, &account.uuid, &head) {
                        self.skin_tex.insert(account.uuid.clone(), texture);
                    }
                }
                None => wanted.push((account.uuid.clone(), account.api_root.clone())),
            }
        }
        if wanted.is_empty() || self.skin_rx.is_some() {
            return;
        }

        let (tx, rx) = std::sync::mpsc::channel();
        self.skin_rx = Some(rx);
        std::thread::spawn(move || {
            let http = aicraft_core::auth::CurlHttp;
            for (uuid, api_root) in wanted {
                let head =
                    aicraft_core::skin::head_for(&http, api_root.as_deref(), &uuid, &data_dir);
                if tx.send((uuid, head)).is_err() {
                    break;
                }
            }
        });
    }

    /// 收后台取回来的头像，变成纹理。
    fn poll_skins(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.skin_rx.take() else {
            return;
        };
        loop {
            match rx.try_recv() {
                Ok((uuid, head)) => match head {
                    Ok(head) => {
                        if let Some(texture) = skin_texture(ctx, &uuid, &head) {
                            self.skin_tex.insert(uuid, texture);
                        }
                    }
                    Err(message) => {
                        // 取不到就退回原版默认皮肤，而不是留一块空白：
                        // 游戏里这会儿显示的也正是 Steve 或 Alex。
                        logging::debug(format!("{} 的皮肤没取到：{}", uuid, message));
                        let head = aicraft_core::skin::default_head(&uuid);
                        if let Some(texture) = skin_texture(ctx, &uuid, &head) {
                            self.skin_tex.insert(uuid, texture);
                        }
                    }
                },
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    self.skin_rx = Some(rx);
                    break;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
            }
        }
    }

    /// 开一个线程，把「资源下载」页缺的图标挨个取回来。
    ///
    /// 一次只跑一个线程：图标是小图，但列表一屏就有 20 个，并发二十条
    /// 连接对 CDN 不客气，对我们也没好处——反正先到的先画。
    fn kick_off_mod_icons(&mut self, ctx: &egui::Context) {
        if self.icon_rx.is_some() {
            // 线程还在跑，等它结束再说
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
            return;
        }
        let mut requests: Vec<(bool, icons::Request)> = self
            .resources
            .icons
            .take_pending()
            .into_iter()
            .map(|r| (false, r))
            .collect();
        requests.extend(
            self.manage_icons
                .take_pending()
                .into_iter()
                .map(|r| (true, r)),
        );
        if requests.is_empty() {
            return;
        }
        logging::debug(format!("去取 {} 个模组图标", requests.len()));
        let (tx, rx) = std::sync::mpsc::channel();
        self.icon_rx = Some(rx);
        std::thread::spawn(move || {
            for (manage, (id, source)) in requests {
                // 本机来的图标不走网络：模组的压在 jar 里，资源包的是 pack.png。
                let bytes = if let Some(path) = source.strip_prefix(icons::JAR_SCHEME) {
                    aicraft_core::modicon::from_jar(std::path::Path::new(path))
                        .map_err(|e| format!("读模组图标失败: {}", e))
                        .and_then(|found| found.ok_or_else(|| "这个模组没带图标".to_string()))
                } else if let Some(path) = source.strip_prefix(icons::PACK_SCHEME) {
                    aicraft_core::resourcepack::icon_at(std::path::Path::new(path))
                        .ok_or_else(|| "这个资源包没带图标".to_string())
                } else if let Some(path) = source.strip_prefix(icons::SAVE_SCHEME) {
                    aicraft_core::packicon::icon_at(std::path::Path::new(path))
                        .ok_or_else(|| "这个存档没留下截图".to_string())
                } else {
                    aicraft_core::transport::fetch_bytes(&source)
                        .map_err(|e| format!("取图标失败: {}", e))
                };
                let result = bytes.and_then(|bytes| {
                    icons::decode(&bytes).ok_or_else(|| "图标格式不认识".to_string())
                });
                if tx.send((manage, id, result)).is_err() {
                    break;
                }
            }
        });
        // 线程不会自己叫醒界面，得让它隔一会儿回来收一次
        ctx.request_repaint_after(std::time::Duration::from_millis(150));
    }

    /// 收图标：成功就上传成纹理，失败就记下来别再试。
    fn poll_mod_icons(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.icon_rx.take() else {
            return;
        };
        loop {
            match rx.try_recv() {
                Ok((manage, id, Ok(image))) => {
                    let cache = if manage {
                        &mut self.manage_icons
                    } else {
                        &mut self.resources.icons
                    };
                    cache.put(ctx, &id, &image);
                }
                Ok((manage, id, Err(message))) => {
                    logging::debug(format!("{} 的图标没取到：{}", id, message));
                    let cache = if manage {
                        &mut self.manage_icons
                    } else {
                        &mut self.resources.icons
                    };
                    cache.mark_failed(&id);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    self.icon_rx = Some(rx);
                    ctx.request_repaint_after(std::time::Duration::from_millis(150));
                    break;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.resources.icons.abandon_requests();
                    self.manage_icons.abandon_requests();
                    break;
                }
            }
        }
    }

    /// 收后台认模组项目的结果：并进 `manage` 那张表，顺手把开着的气泡改对。
    fn poll_mod_slugs(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.slug_rx.take() else {
            return;
        };
        loop {
            match rx.try_recv() {
                Ok((found, asked)) => {
                    logging::debug(format!(
                        "认出来 {} 个模组是 Modrinth 上的哪一页（问过 {} 个）",
                        found.len(),
                        asked.len()
                    ));
                    // 认出来的并进表里；没认出来的记成「问过了、没有」——
                    // 否则玩家每进一次管理页，都要为同一批 jar 重算一遍指纹。
                    let known: std::collections::HashSet<&std::path::PathBuf> =
                        found.iter().map(|(path, _)| path).collect();
                    let missing: Vec<aicraft_core::modslug::Ask> = asked
                        .into_iter()
                        .filter(|ask| !known.contains(&ask.path))
                        .collect();
                    manage::remember_asked(&missing);
                    manage::remember_projects(found);
                    if let Some(state) = self.manage.as_mut() {
                        state.refresh_mod_links();
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    self.slug_rx = Some(rx);
                    ctx.request_repaint_after(std::time::Duration::from_millis(150));
                    break;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
            }
        }
    }

    /// 把管理页排队的模组送去后台认一遍（是哪个 Modrinth 项目）。
    ///
    /// 跟取图标一样一次只开一个线程：算一个指纹要把那个 jar 从头读到尾，
    /// 并发开一堆只会让磁盘排队排得更久。
    fn kick_off_mod_slugs(&mut self, ctx: &egui::Context) {
        if self.slug_rx.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
            return;
        }
        let Some(state) = self.manage.as_mut() else {
            return;
        };
        let asks = state.take_slug_asks();
        if asks.is_empty() {
            return;
        }
        logging::debug(format!("去认 {} 个模组的 Modrinth 项目", asks.len()));
        let (tx, rx) = std::sync::mpsc::channel();
        self.slug_rx = Some(rx);
        std::thread::spawn(move || {
            // 缓存每次现读现写：它是别的会话也可能在改的一张小表，
            // 常驻在内存里反而会拿一份旧答案盖掉别人刚存的新答案。
            let path = aicraft_core::modslug::Cache::path();
            let mut cache = aicraft_core::modslug::Cache::load(&path);
            let found = aicraft_core::modslug::resolve(&asks, &mut cache, |done, total, what| {
                logging::debug(format!("认得 {} / {}：{}", done, total, what));
            });
            // 写不回去不算失败：那只是「下次还得再问一遍网络」。
            if let Err(message) = cache.save(&path) {
                logging::warn(format!("模组项目缓存没写成: {}", message));
            }
            let _ = tx.send((found, asks));
        });
        ctx.request_repaint_after(std::time::Duration::from_millis(150));
    }

    /// 「备份并重新开始」：把读不开的账号文件挪到备份位置，让保存这条路重新通。
    ///
    /// 启动时已经试过一次（见 [`Self::restore_saved_account`]），但那时文件可能正被
    /// 杀毒软件占着，挪不动。玩家自己按下去是第二次机会 —— 此刻他多半刚关掉那个
    /// 程序，正是能挪的时候。
    fn restart_accounts_store(&mut self) {
        let path = store::default_path();
        let quarantine = store::quarantine_unreadable(&path, "你点了「备份并重新开始」");
        self.restore_saved_account();
        // 挪开了才算成功；restore 成功时它自己会把警告清掉。
        if quarantine.moved {
            self.store_warning = Some(match &quarantine.backup {
                Some(saved) => format!(
                    "旧的账号文件已移至 {}，现在可以重新登录。如需找回账号，请将备份改回原名后重新打开。",
                    saved.display()
                ),
                None => "无法读取的账号文件已移开，现在可以重新登录。".to_string(),
            });
        }
    }

    fn restore_saved_account(&mut self) {
        let path = store::default_path();
        self.accounts = match AccountStore::load(&path) {
            Ok(store) => {
                self.store_warning = None;
                store
            }
            Err(message) => {
                // 文件在、但读不开：多半是凭证跟的是另一台电脑（或文件被改过）。
                // 这种情况玩家该看到一句原因，而不是账号悄悄消失。
                //
                // 更要紧的是：内存里现在是空列表，之后任何一次保存都会把磁盘上
                // 那份覆盖掉。所以先备份，再把备份路径摆到玩家眼前。
                // 坏掉的原件要挪开（见 store::quarantine_unreadable）：留在原地的话，
                // 之后每次保存都会被「别拿空列表覆盖」那道守卫顶回来，玩家删不掉也加不进。
                let quarantine = store::quarantine_unreadable(&path, &message);
                self.store_warning = Some(match (&quarantine.backup, quarantine.moved) {
                    (Some(saved), true) => format!(
                        "账号文件无法读取（{}）。原件已移至 {}，请勿急于重新登录，先确认该备份仍然存在。如需找回账号，请将备份改回 accounts.json 后重新打开。",
                        message,
                        saved.display()
                    ),
                    (Some(saved), false) => format!(
                        "账号文件无法读取（{}）。原件已备份至 {}，请勿急于重新登录，先确认该备份仍然存在。",
                        message,
                        saved.display()
                    ),
                    (None, _) => format!(
                        "账号文件无法读取（{}），且备份未能完成。请手动复制一份 {} 并妥善保存。",
                        message,
                        path.display()
                    ),
                });
                AccountStore::default()
            }
        };
        if stale_offline_name(&self.settings.offline_name, &self.accounts.accounts) {
            self.settings.offline_name.clear();
            self.persist_settings_quietly();
        }

        let Some(stored) = self.accounts.current().cloned() else {
            return;
        };
        self.username = stored.name.clone();
        self.account = Some(stored.to_account());
        if stored.offline {
            logging::info(format!("当前账号：离线 {}", stored.name));
        } else if stored.is_third_party() {
            logging::info(format!("已找回第三方账号 {}", stored.name));
        } else {
            logging::info(format!("已找回正版账号 {}", stored.name));
        }
    }

    /// 在文件锁里改一次账号列表：拿锁 → 严格重读 → 改 → 写回，整段不被打断。
    ///
    /// 不能再走「改内存里的列表、再整体写回」那条路：后台的续期线程，或者另一个
    /// 启动器实例，可能刚好把新的 refresh token 写进文件，而这边手里还是旧的 ——
    /// 一写就把对方刚换到的（一次性的）令牌盖掉，那个令牌再也拿不回来。
    ///
    /// 写失败时不改内存：宁可让玩家看到「没能存下来」，也不要让界面显示一个
    /// 磁盘上并不存在的账号。
    ///
    /// 返回「存下来了没有」。调用方拿到 false 就**别再动界面上那几样附属物**
    /// （删账号时的皮肤库、切换账号时的名字）：磁盘上还留着的账号，不该在
    /// 界面上已经消失或者已经换人。
    fn edit_accounts<F>(&mut self, work: F) -> bool
    where
        F: FnOnce(&mut AccountStore) -> Result<(), String>,
    {
        let path = store::default_path();
        // 等锁只给 1 秒：这里跑在界面线程上，而对方可能正抱着锁跨五跳网络。
        // 干等下去玩家看到的就是「点了没反应」，不如老实说「这会儿腾不出手」。
        let wait = std::time::Duration::from_millis(ACCOUNT_EDIT_WAIT_MS);
        match store::update_within(&path, wait, work) {
            Ok(saved) => {
                self.accounts = saved;
                self.store_warning = None;
                true
            }
            Err(e) => {
                logging::warn(format!("保存账号列表失败: {}", e));
                // 写不进去要让人看见：多半是磁盘上那份读不开、被保护着没覆盖。
                // 只丢进日志的话，玩家会觉得「我刚改的怎么又没了」。
                self.store_warning = Some(format!("账号未能保存：{}", e));
                false
            }
        }
    }

    /// 给一个账号续一次期。
    ///
    /// 正版和皮肤站走的是两条完全不同的路，`StoredAccount::refresh_any`
    /// 在 core 里收口了这件事；这里只负责挑线程、写回文件、清头像缓存。
    fn start_refresh(&mut self, uuid: &str, then_load: bool) {
        let uuid = uuid.to_string();
        if self.refresh_rx.is_some() {
            self.refresh_error = Some("上一轮刷新尚未结束，请稍候。".to_string());
            return;
        }
        let Some(target) = self
            .accounts
            .accounts
            .iter()
            .find(|a| a.uuid == uuid.clone())
            .cloned()
        else {
            return;
        };
        if !target.can_refresh() {
            self.refresh_error = Some("离线账号没有可续期的令牌，请更换名称后另存一份。".to_string());
            return;
        }
        let name = target.name.clone();
        self.refresh_error = None;
        self.renew_then_load = then_load;
        let client_id = match auth::client_id() {
            Ok(id) => id,
            Err(e) => {
                self.refresh_error = Some(describe_auth_error(e));
                return;
            }
        };
        let path = store::default_path();
        let (tx, rx) = std::sync::mpsc::channel();
        self.refresh_rx = Some(rx);
        self.refresh_uuid = Some(target.uuid.clone());
        std::thread::spawn(move || {
            // 续期整段（拿锁、读、换令牌、存盘）都在 core 里收口：
            // 中间不能让另一个进程插进来把刚换到的令牌盖掉。
            // 这是玩家亲手按的「刷新」，哪怕令牌看着还新也照续 ——
            // 按了没反应比多跑一趟网络更让人困惑。
            let result = match store::renew_in_place(
                &path,
                &target.uuid,
                &auth::CurlHttp,
                client_id,
                true,
                |_| {},
            ) {
                Ok(stored) => Ok(stored.name),
                Err(store::RenewError::Auth(e)) => Err(describe_auth_error(e)),
                Err(store::RenewError::Store(e)) => Err(e),
            };
            let _ = tx.send((uuid, result));
        });
        aicraft_core::audit::action(format!("账户：刷新 {}", name));
    }

    /// 收续期的结果：写回缓存、必要时清头像让人重取。
    fn poll_refresh(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.refresh_rx.take() else {
            return;
        };
        // 无论这一轮是成是败，转过的那张卡片都得把手放下 —— 失败时让圈
        // 一直转着，玩家会以为还在试，其实线程早就结束了。
        loop {
            match rx.try_recv() {
                Ok((uuid, result)) => {
                    // 先取走：失败时也得清掉，否则下一次手动刷新会莫名其妙多读一遍档案。
                    let then_load = std::mem::take(&mut self.renew_then_load);
                    self.finish_refresh(&uuid, result, then_load);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    self.refresh_rx = Some(rx);
                    // 线程还活着：只有在这一刻才算「还在刷新」。
                    // 线程没起来（Disconnected）时下面会把圈停掉。
                    ctx.request_repaint_after(std::time::Duration::from_millis(120));
                    return;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
            }
        }
        // 走到这儿只有一种可能：发结果那一端没了。收手。
        self.refresh_uuid = None;
    }

    /// 一轮续期回来了：写回缓存、必要时清头像让人重取。
    ///
    /// `then_load` 是「玩家按这颗按钮是为了修好过期」：令牌换到新的之后，
    /// 顺手拿新令牌把档案重读一遍，别让那句红字在原地多挂一轮。
    fn finish_refresh(&mut self, uuid: &str, result: Result<String, String>, then_load: bool) {
        match result {
            Ok(name) => {
                // 名字可能变了（皮肤站改过名），整份重读最省事。
                self.accounts = AccountStore::load_or_default(&store::default_path());
                if self.account.as_ref().map(|a| a.uuid.clone()).as_deref() == Some(uuid) {
                    self.username = name.clone();
                    self.settings.clamp();
                    if let Err(e) = self.settings.save(&settings_path()) {
                        logging::warn(format!("保存设置失败: {}", e));
                    }
                    if let Some(stored) = self.accounts.accounts.iter().find(|a| a.uuid == uuid) {
                        self.account = Some(stored.to_account());
                    }
                }
                self.refresh_error = None;
                logging::info(format!("已刷新账号 {}", name));
                if then_load
                    && let Some(fresh) = self
                        .accounts
                        .accounts
                        .iter()
                        .find(|a| a.uuid == uuid)
                        .cloned()
                {
                    self.wardrobe.load(&fresh);
                }
            }
            Err(e) => {
                logging::warn(format!("刷新账号失败：{}", e));
                self.refresh_error = Some(e);
            }
        }
    }

    /// 切到另一个账号：改当前账号、改界面上的名字与登录态。
    fn switch_account(&mut self, uuid: &str) {
        let mut found = false;
        let saved = self.edit_accounts(|saved| {
            found = saved.select(uuid);
            Ok(())
        });
        // 没存下来就别换界面：磁盘上那个「当前账号」还是老的，界面照着改了
        // 就成了下次启动会自己跳回去的假象。
        if !found || !saved {
            return;
        }
        if let Some(stored) = self.accounts.current().cloned() {
            logging::info(format!(
                "切到{}账号 {}",
                if stored.offline {
                    "离线"
                } else if stored.is_third_party() {
                    "第三方"
                } else {
                    "微软"
                },
                stored.name
            ));
            self.username = stored.name.clone();
            self.account = Some(stored.to_account());
            self.persist_settings_quietly();
        }
    }

    /// 从账号列表里删掉一个账号。
    ///
    /// 删的可能正是当前账号：那就退回到列表里剩下那一个；一个都不剩就把
    /// 界面上的名字一起清掉（右上角会回到「未配置」，点启动会先让你配账户）。
    fn remove_account(&mut self, uuid: &str) {
        let Some(found) = self.accounts.accounts.iter().find(|a| a.uuid == uuid) else {
            return;
        };
        let name = found.name.clone();
        let kind = account_kind(found);
        let was_current = self.account.as_ref().map(|a| a.uuid.as_str()) == Some(uuid);

        let mut removed = false;
        let saved = self.edit_accounts(|saved| {
            removed = saved.remove(uuid);
            Ok(())
        });
        // 写盘失败时到此为止：账号还在磁盘上，皮肤库、贴图缓存就不能先清掉 ——
        // 清了之后重新打开启动器，账号回来了，皮肤却已经找不回来了。
        if !removed || !saved {
            return;
        }
        self.wardrobe.forget(uuid);
        self.offline_skin.forget(uuid);
        self.offline_card_skin.forget(uuid);
        self.skin_tex.remove(uuid);
        self.skin_tried.remove(uuid);
        // 皮肤库是账号的附属物：账号走了，那一架贴图也就没有主人了。
        // 删失败不挡着把账号删掉 —— 账号已经没了，留个提示比回滚更实在。
        if let Err(e) = aicraft_core::skinlib::purge(uuid) {
            logging::warn(format!("{}（账号已移除，皮肤库还留在原地）", e));
        }
        // 离线皮肤是随账号走的附属数据：账号走了就一起清掉。
        if let Err(e) =
            aicraft_core::offline_skin::purge(&aicraft_core::settings::accounts_dir(), uuid)
        {
            logging::warn(format!("{}（账号已移除，离线皮肤还留在原地）", e));
        }
        logging::info(format!("已移除{}账号 {}", kind, name));

        if was_current {
            self.account = None;
            self.apply_current_account();
        }
    }

    /// 按 `AccountStore` 里记着的当前账号，刷新界面上的名字与登录态。
    fn apply_current_account(&mut self) {
        match self.accounts.current().cloned() {
            Some(next) => {
                self.username = next.name.clone();
                self.account = Some(next.to_account());
            }
            None => {
                self.username.clear();
                self.account = None;
            }
        }
        self.persist_settings_quietly();
    }

    /// 左栏「当前账户」那块显示谁：永远是**启动游戏真正会用的**那个号。
    ///
    /// 它不跟着右边页签走。理由很实在：这块的头衔是「当前账户」，
    /// 玩家看它是为了确认「点了启动会以谁的身份进去」。以前它跟着页签
    /// 换成「离线 / 正版 / 第三方」里各自那一条，切到「正版账户」页
    /// 就会显示一个其实没在用的号 —— 那是会误导人的。
    ///
    /// 优先读账号列表里记着的当前账号；一个都没存时退回界面上那个
    /// 手输的离线名字（`username`），这时候还没进列表，但它就是会用的号。
    fn current_account_label(&self) -> Option<(String, &'static str)> {
        if let Some(stored) = self.accounts.current() {
            return Some((stored.name.clone(), account_kind_title(stored)));
        }
        // 刚登录、还没存进列表的号：它确实就是这次会用的那个，不能因为
        // 「文件里没有」就显示成未配置 —— 那会让人以为登录没成功。
        if let Some(account) = &self.account
            && account.access_token != "0".repeat(32) {
            return Some((
                account.username.clone(),
                if account.api_root.is_some() {
                    "第三方"
                } else {
                    "微软"
                },
            ));
        }
        if !self.username.trim().is_empty() {
            // 还没入库的离线名字：它照样会被填进 `--username`。
            return Some((self.username.clone(), "离线"));
        }
        None
    }


    /// 弹出系统文件夹选择框挑游戏目录。
    ///
    /// 对话框会阻塞它所在的线程，所以扔到后台线程里开；
    /// 选中的路径经通道回到主线程，再改 `game_dir` 并重新扫描。
    fn pick_game_dir(&mut self) {
        if self.folder_rx.is_some() {
            return;
        }
        let initial = self.game_dir.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let result = pick_folder_blocking(&initial);
            let _ = tx.send(result);
        });
        self.folder_rx = Some(rx);
    }

    /// 挑一个已有的服务端文件夹，认出来是什么就加进列表。
    ///
    /// 玩家手上多半已经开着一个服了——可能是半年前从别处下的、也可能
    /// 是 HMCL 之类别的启动器建的。让他重装一遍不现实，所以这里只读：
    /// 认核心、认版本，认不出来就当没这个目录。
    fn pick_server_folder(&mut self) {
        if self.server_folder_rx.is_some() {
            return;
        }
        let initial = self
            .settings
            .server_dirs
            .first()
            .cloned()
            .unwrap_or_else(|| self.game_dir.clone());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(pick_folder_blocking(&initial));
        });
        self.server_folder_rx = Some(rx);
    }

    /// 收「挑服务端文件夹」的结果。
    fn poll_server_folder(&mut self) {
        let Some(rx) = self.server_folder_rx.take() else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(Some(path))) => self.adopt_server_folder(path),
            Ok(Ok(None)) => {}
            Ok(Err(message)) => self.servers.notice = Some((message, true)),
            Err(TryRecvError::Empty) => self.server_folder_rx = Some(rx),
            Err(TryRecvError::Disconnected) => {}
        }
    }

    /// 玩家挑了一个文件夹之后：不管认不认得出，都先让它出现在列表里。
    ///
    /// 认不出核心也照样加进去（标成「空目录」）——他刚点了「添加」，
    /// 列表里什么都不出现只会让人以为操作失败了。真要装，从那张卡片上装。
    fn adopt_server_folder(&mut self, path: PathBuf) {
        let picked = path.display().to_string();
        let key = picked.to_lowercase();
        if self
            .settings
            .server_dirs
            .iter()
            .any(|dir| dir.to_lowercase() == key)
        {
            self.servers.notice = Some(("这个文件夹已在列表中。".to_string(), false));
            return;
        }
        match aicraft_core::server::probe_any(&path) {
            Some(found) => {
                aicraft_core::audit::action(format!(
                    "服务端：把 {} 接进列表（{}）",
                    picked,
                    if found.recognized {
                        found.summary()
                    } else {
                        "没认出核心".to_string()
                    }
                ));
                self.settings.server_dirs.push(picked);
                self.persist_settings_quietly();
                self.servers
                    .set_extra(&self.settings.server_dirs, &self.settings.hidden_server_dirs);
                // 不弹提示卡片：加进来之后列表里那一行已经把该说的都说了
                // （认出来的写核心和版本，认不出的标「空目录」）。再顶一张
                // 卡片复述一遍，等于让玩家读两遍同一句话。
                self.servers.notice = None;
            }
            None => {
                // 连目录都不是（被删掉了？），说清楚就行
                self.servers.notice = Some((format!("{} 无法读取，请更换文件夹。", picked), true));
            }
        }
    }

    /// 在某个目录里装核心：进三步流程，目标路径预设成它。
    ///
    /// `existing` 区分两种来路：空目录是「装一个新的」，管理页是「往这个
    /// 已经有东西的目录里补一个核心」。两者最后都走 `server::reinstall`
    /// （允许目录非空、失败不删目录），因为玩家可能已经往里面放过东西了。
    /// 后者允许目录里已经有东西，名字也跟着目录走、不给改。
    fn install_server_into(&mut self, path: PathBuf) {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        aicraft_core::audit::action(format!("服务端：在 {} 里安装核心", path.display()));
        self.servers.form = serverui::Form {
            open: true,
            step: serverui::Step::Version,
            name,
            target: Some(path),
            existing: true,
            memory_mb: self.settings.memory_mb(),
            ..serverui::Form::default()
        };
        self.servers.notice = None;
    }

    /// 弹文件选择框挑一个 java 可执行文件。
    ///
    /// 对话框会阻塞它所在的线程，所以扔到后台；挑完之后在那里就地跑一次
    /// `java -version` 确认它真是个能用的 Java，再回传解析好的运行时 ——
    /// 主线程不做任何磁盘/进程操作。
    fn pick_java(&mut self) {
        if self.java_rx.is_some() {
            return;
        }
        let initial = self
            .settings
            .java_path
            .as_ref()
            .and_then(|p| p.parent())
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| {
                aicraft_core::settings::official_game_dir()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default()
            });
        let (tx, rx) = mpsc::channel::<JavaPick>();
        std::thread::spawn(move || {
            let result = pick_java_blocking(&initial).map(|picked| {
                picked.map(|path| {
                    // 探一次：不是 java.exe、或者跑不起来，在这里就发现，
                    // 而不是等到点「启动游戏」才报「找不到运行时」。
                    match aicraft_core::java::probe_java(&path) {
                        Some(rt) => Ok(rt),
                        None => Err(format!("这个文件不是可用的 Java 运行时：{}", path.display())),
                    }
                })
            });
            let _ = tx.send(result);
        });
        self.java_rx = Some(rx);
    }

    /// 收 Java 选择框的结果。
    fn poll_java_pick(&mut self) {
        let Some(rx) = self.java_rx.take() else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(Some(Ok(rt)))) => {
                let major = rt.major_version;
                let version = rt.version_string.clone();
                let path = rt.path.display().to_string();
                if self.java_scan.add(rt) {
                    logging::info(format!("已添加 Java {}（{}）", major, version));
                    self.java_scan.note = Some(format!("已添加 Java {}（{}）", major, version));
                    // 记进设置，下次启动就不用再挑一遍。已经在里面的不重复记。
                    // 这里直接落盘而不是等设置页比对：玩家可能压根不在设置页，
                    // 那一帧的 before/after 比对根本不会发生。
                    if !self
                        .settings
                        .java_paths
                        .iter()
                        .any(|p| p.eq_ignore_ascii_case(&path))
                    {
                        self.settings.java_paths.push(path);
                        self.persist_settings_quietly();
                    }
                } else {
                    // 列表里已经有这个 Java 了。玩家挑它的本意是「用这个」，
                    // 所以顺手切过去——总比点了半天什么都没发生要好。
                    logging::info(format!("Java {} 已在列表中，切换到它", major));
                    self.java_scan.note =
                        Some(format!("Java {}（{}）已在列表中，已切换至该项", major, version));
                    let picked = std::path::PathBuf::from(&path);
                    if self.settings.java_path.as_ref() != Some(&picked) {
                        self.settings.java_path = Some(picked);
                        self.persist_settings_quietly();
                    }
                }
            }
            Ok(Ok(Some(Err(message)))) => {
                logging::warn(message.clone());
                self.java_scan.error = Some(message);
            }
            Ok(Ok(None)) => {}
            Ok(Err(message)) => {
                logging::warn(message.clone());
                self.java_scan.error = Some(message);
            }
            Err(TryRecvError::Empty) => self.java_rx = Some(rx),
            Err(TryRecvError::Disconnected) => {
                self.java_scan.error = Some("选择 Java 时线程意外终止".to_string());
            }
        }
    }

    /// 收文件夹选择框的结果。取消（Ok(None)）时什么都不改。
    ///
    /// 选中的目录同时进「目录列表」，这样用户从列表里还能切回去；官方目录
    /// 与当前目录不进（前者现算、后者本来就有一行）。
    fn poll_folder_pick(&mut self) {
        let Some(rx) = self.folder_rx.take() else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(Some(path))) => {
                let picked = path.display().to_string();
                let official = aicraft_core::settings::official_game_dir()
                    .map(|p| p.display().to_string().to_lowercase())
                    .unwrap_or_default();
                let key = picked.to_lowercase();
                // 官方目录那一行被用户移掉时，官方路径就不再由那行代表——
                // 这时把它当普通目录记进列表，否则它既没有行、也点不到。
                let official_is_hidden_row = self.settings.hide_official_dir && key == official;
                if !key.is_empty()
                    && (key != official || official_is_hidden_row)
                    && !self
                        .settings
                        .game_dirs
                        .iter()
                        .any(|d| d.to_lowercase() == key)
                {
                    self.settings.game_dirs.push(picked.clone());
                    self.rows_changed();
                }
                self.set_game_dir(picked);
            }
            Ok(Ok(None)) => {}
            Ok(Err(message)) => logging::info(message),
            // 还没选完，把接收端放回去等下一帧
            Err(TryRecvError::Empty) => self.folder_rx = Some(rx),
            // 线程已经结束却没发结果，按取消处理
            Err(TryRecvError::Disconnected) => {}
        }
    }

    /// 目录列表换了一批行（加了、删了、官方那行显隐变了）：进场重播一次。
    ///
    /// 只重播目录列表，不动版本列表那份时间戳——两个列表在侧栏里是
    /// 两个不同的页，一处改动不该把另一页也重新演一遍。
    fn rows_changed(&mut self) {
        self.dirs_reveal_at = Some(theme::Clock::new());
    }

    /// 扫描版本目录。界面上唯一碰磁盘的地方，必须快。
    fn rescan(&mut self) {
        let started = std::time::Instant::now();
        self.versions.clear();
        self.selected = None;

        let dir = PathBuf::from(&self.game_dir).join("versions");
        let Ok(entries) = std::fs::read_dir(&dir) else {
            logging::warn(format!("无法读取版本目录: {}", dir.display()));
            return;
        };

        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let json_path = path.join(format!("{}.json", name));
            if !json_path.is_file() {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&json_path) else {
                continue;
            };
            // 清单仍要整份解析一遍：解析不出形状的目录本来就不该出现在列表里。
            // 解析出来的字段这一页已经不读了 —— 详情卡片撤掉之后，行上只剩下
            // 名字和加载器那枚形状。
            if parse_version(&text).is_err() {
                continue;
            }
            self.versions.push(VersionEntry {
                name: name.to_string(),
                loader: aicraft_core::loader::detect_in_text(&text, name).map(|(kind, _)| kind),
            });
        }

        self.versions.sort_by_key(|entry| entry.name.to_lowercase());
        self.last_scan_ms = started.elapsed().as_millis();
        // 换了一批行，进场重播一次。刷新按钮和首次扫描都走这里。
        self.rows_reveal_at = Some(theme::Clock::new());
        if !self.versions.is_empty() {
            // 优先回到上次选中的那个版本；它被删掉了才退回第一个。
            // 每次开启动器都重置成第一个，等于让玩家每天重新点一遍。
            let remembered = &self.settings.selected_version;
            self.selected = self
                .versions
                .iter()
                .position(|entry| &entry.name == remembered)
                .or(Some(0));
        }
        let count = self.versions.len();
        let ms = self.last_scan_ms;
        logging::info(format!("发现 {} 个版本（{} ms）", count, ms));
    }

    /// 换一个选中的版本，并且把它记进设置。
    ///
    /// 选版本是玩家的一个决定，不是临时高亮 —— 下次打开启动器还该是它。
    fn select_version(&mut self, index: usize) {
        self.selected = Some(index);
        let name = self.versions.get(index).map(|entry| entry.name.clone());
        if let Some(name) = name
            && self.settings.selected_version != name {
            self.settings.selected_version = name;
            self.persist_settings_quietly();
        }
    }

    /// 升级完成之后那张「结果」弹窗。
    ///
    /// 它存在的理由只有一个：把没跟过去的模组摊开说清楚。报告里写得再细，
    /// 全塞进操作日志也没人翻 —— 玩家下次启动才发现少了几个模组，那时
    /// 已经不知道当初是哪一步弄丢的。
    fn upgrade_done_modal(&mut self, ctx: &egui::Context) {
        let Some(report) = self.upgrade_done.clone() else {
            return;
        };
        let mut close = false;
        let response = egui::Modal::new(egui::Id::unique("aicraft-upgrade-done"))
            .frame(theme::dialog_frame())
            .show(ctx, |ui| {
                ui.set_width(470.0);
                ui.label(
                    egui::RichText::new("升级完成")
                        .size(16.0)
                        .strong()
                        .color(theme::TEXT),
                );
                ui.add_space(2.0);
                let loader = match &report.loader {
                    Some((kind, version)) => format!("{} {}", kind.label(), version),
                    None => "纯原版".to_string(),
                };
                ui.label(
                    egui::RichText::new(format!(
                        "{} · Minecraft {} · {}，已迁移 {} 个文件 / {}",
                        report.instance,
                        report.game_version,
                        loader,
                        report.copied,
                        human_size(report.copied_bytes as f64)
                    ))
                    .size(11.5)
                    .color(theme::TEXT_WEAK),
                );
                ui.add_space(12.0);

                if !report.mod_gaps.is_empty() {
                    // 「没跟上」其实分两种，不能混在一句标题下：认不出的模组
                    // 原样搬了过去，只是可能在新版本上跑不起来；认得出但新底座
                    // 上没有可用版本的，才是真的留在了原实例里。
                    let left: Vec<&aicraft_core::upgrade::ModGap> = report
                        .mod_gaps
                        .iter()
                        .filter(|gap| !gap.carried_over)
                        .collect();
                    let carried: Vec<&aicraft_core::upgrade::ModGap> = report
                        .mod_gaps
                        .iter()
                        .filter(|gap| gap.carried_over)
                        .collect();
                    ui.label(
                        egui::RichText::new(format!(
                            "有 {} 个模组需要留意",
                            report.mod_gaps.len()
                        ))
                        .size(11.5)
                        .color(theme::WARN),
                    );
                    ui.add_space(4.0);
                    egui::ScrollArea::vertical()
                        .id_salt("aicraft-upgrade-gaps")
                        .max_height(200.0)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            egui::Frame::NONE
                                .fill(theme::BG_BOTTOM)
                                .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
                                .inner_margin(egui::Margin::symmetric(10, 8))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    let groups = [
                                        (
                                            format!("未迁移，留在原实例（{} 个）", left.len()),
                                            &left,
                                        ),
                                        (
                                            format!(
                                                "已原样迁移，可能无法在新版本上运行（{} 个）",
                                                carried.len()
                                            ),
                                            &carried,
                                        ),
                                    ];
                                    let mut first = true;
                                    for (heading, group) in groups {
                                        if group.is_empty() {
                                            continue;
                                        }
                                        if !first {
                                            ui.add_space(6.0);
                                        }
                                        first = false;
                                        ui.label(
                                            egui::RichText::new(heading)
                                                .size(10.5)
                                                .color(theme::TEXT_FAINT),
                                        );
                                        ui.add_space(3.0);
                                        for gap in group {
                                            let name = gap.title.clone().unwrap_or_else(|| {
                                                gap.filename.clone()
                                            });
                                            ui.label(
                                                egui::RichText::new(name)
                                                    .size(12.0)
                                                    .color(theme::TEXT),
                                            );
                                            ui.label(
                                                egui::RichText::new(&gap.reason)
                                                    .size(10.5)
                                                    .color(theme::TEXT_FAINT),
                                            );
                                            ui.add_space(4.0);
                                        }
                                    }
                                });
                        });
                    ui.add_space(8.0);
                }

                if !report.mod_failures.is_empty() {
                    ui.label(
                        egui::RichText::new(format!(
                            "{} 个模组更新版本失败",
                            report.mod_failures.len()
                        ))
                        .size(11.0)
                        .color(theme::WARN),
                    );
                    for line in report.mod_failures.iter().take(6) {
                        ui.label(
                            egui::RichText::new(line)
                                .size(10.5)
                                .color(theme::TEXT_FAINT),
                        );
                    }
                    ui.add_space(8.0);
                }

                if report.mod_gaps.is_empty() && report.mod_failures.is_empty() {
                    ui.label(
                        egui::RichText::new("所有模组均已更新至新版本，可进入新实例查看。")
                            .size(11.0)
                            .color(theme::TEXT_WEAK),
                    );
                    ui.add_space(8.0);
                }

                ui.horizontal(|ui| {
                    if theme::dialog_primary_button(ui, "知道了", true, 110.0).clicked() {
                        close = true;
                    }
                });
            });
        if response.should_close() {
            close = true;
        }
        if close {
            self.upgrade_done = None;
        }
    }

    fn selected_version(&self) -> Option<&VersionEntry> {
        self.selected.and_then(|i| self.versions.get(i))
    }

    /// 起一个后台任务，统一处理状态切换。
    fn spawn_task<F>(&mut self, label: String, job: F)
    where
        F: FnOnce(Sender<TaskMsg>) -> Result<(), String> + Send + 'static,
    {
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.busy = Some(label);

        let tx2 = tx.clone();
        std::thread::spawn(move || {
            let result = job(tx2.clone());
            let _ = tx2.send(TaskMsg::Finished(result));
        });
    }

    /// 打开「账户」页：默认停在微软这一分区 —— 这一页现在的职责就是登录，
    /// 已经有账号的话右上角有那颗绿按钮，直接就能开。
    fn open_account(&mut self) {
        // 离线名字和「当前登录的是谁」是两回事：这里取设置里存的那个，
        // 没存过就是空的，不去借当前账号的名字。
        self.account_draft = self.settings.offline_name.trim().to_string();
        // 这一页现在的职责就是登录：进来先看「已保存账户」，已经登录过的
        // 号在那儿，点一下就能用；要新登一个，左边那两个页签就在旁边。
        self.account_section = AccountSection::List;
        self.account_open = true;
        self.account_closing = false;
        // 账户页整页盖住主界面：启动时那次侧栏滑入到此为止，之后回来不再重播。
        self.side_nav.cover();
        // 左栏从主界面导航的宽度（146）起跑，在 0.20 秒内长到本页的 178，
        // 文字同步淡入。换分区时不再重播（那是内容的事）。
        self.account_nav.start(
            theme::NavShape::new(NAV_WIDTH, 0.0),
            theme::NavShape::new(ACCOUNT_NAV_W, 1.0),
        );
        self.start_account_anim();
    }

    /// 关账户页：先让左栏从当前形态收到主界面导航的宽度（146）、文字淡出，
    /// 收完再真的收起来；右栏内容跟着文字一起淡出。
    ///
    /// 顺序反了的话面板当场消失，动画连一帧都播不出来。
    fn close_account(&mut self) {
        if !self.settings.animate_ui {
            self.account_close_due = true;
            return;
        }
        // 从这一刻的形态接着往回收：若进页时长到一半就被叫回，不会先跳回 178。
        let from = self.account_nav.current();
        self.account_closing = true;
        self.account_nav
            .start(from, theme::NavShape::new(NAV_WIDTH, 0.0));
        // 这里不能再重播进场：退场时账户页还要在屏上停 0.20 秒让左栏收窄淡出，
        // 此刻若把页头与卡片的时间戳重置，它们会原地重播一遍进场 —— 页头
        // 从上面落下来、卡片从下面浮上来，看起来就是返回主页时「弹了一下」。
    }

    /// 账户页左栏这一帧的形态；退场收完时登记 `account_close_due`。
    ///
    /// 进页时宽度从 146 长到 178、文字淡入；退场时由 [`Self::close_account`] 起的
    /// 反向 tween 把宽度收到 146、文字淡出。收完的这一帧 `account_closing`
    /// 仍保持为真（内容按全透明画），下一帧开头才在 `logic` 里真正收起 ——
    /// 不能当场收：此刻本帧的账户页已经画完，父 `Ui` 的光标还在底部。
    fn account_nav_shape(&mut self, ctx: &egui::Context) -> theme::NavShape {
        let (shape, done) = account_nav_step(
            &mut self.account_nav,
            self.account_closing,
            self.settings.animate_ui,
            ctx,
        );
        if done {
            self.account_close_due = true;
            // 这一刻已经没有动画在跑了，没人 request_repaint 的话界面会停在这儿
            // 等鼠标动一下，账户页就一直收不起来。
            ctx.request_repaint();
        }
        shape
    }

    /// 账户页整套进场从头播一遍：页头先滑进来，卡片再依次浮上来。
    ///
    /// 进页面、换分区都走这里 —— 换分区等于换了一批内容，只重播卡片那一段
    /// 会让页头孤零零地留在原地，看着像没换过。
    fn start_account_anim(&mut self) {
        self.account_slide_at = Some(theme::Clock::new());
        self.account_reveal_at = Some(theme::Clock::new());
    }

    /// 确保登录状态对象在（账号窗口里点「登录」时用）。客户端 ID 用内置常量。
    fn open_login(&mut self) {
        if self.login.is_some() {
            return;
        }
        self.login = Some(LoginState {
            busy: false,
            device_code: None,
            device_copied: false,
            device_opened: false,
            device_message: String::new(),
            browser_url: None,
            status: String::new(),
            error: None,
            phase: None,
            rx: None,
            cancel: None,
            cancelled: false,
        });
    }

    /// 起一个登录后台线程。两种流程（浏览器/设备码）的最后几步相同，
    /// 所以闭包的返回值统一是 `MinecraftAccount`。
    fn spawn_login<F>(&mut self, job: F)
    where
        F: FnOnce(Sender<LoginMsg>, aicraft_core::cancel::CancelToken)
                -> Result<aicraft_core::MinecraftAccount, String>
            + Send
            + 'static,
    {
        let Some(login) = self.login.as_mut() else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        let cancel = aicraft_core::cancel::CancelToken::new();
        login.cancel = Some(cancel.clone());
        login.cancelled = false;
        login.rx = Some(rx);
        login.busy = true;
        login.error = None;
        login.device_code = None;
        login.device_copied = false;
        login.device_opened = false;
        login.device_message.clear();
        login.browser_url = None;
        login.status = "正在连接微软…".to_string();
        login.phase = None;

        std::thread::spawn(move || {
            let result = job(tx.clone(), cancel);
            let _ = tx.send(LoginMsg::Done(result));
        });
    }

    /// 浏览器授权码 + PKCE：最接近玩家平时的「点登录跳浏览器」体验。
    fn start_login_browser(&mut self) {
        if self.login.is_none() {
            return;
        }
        let client_id = match auth::client_id() {
            Ok(id) => id,
            Err(e) => {
                logging::warn(describe_auth_error(e));
                return;
            }
        };

        self.spawn_login(move |tx, cancel| {
            let http = auth::CurlHttp;
            let login = msa::BrowserLogin::start(client_id).map_err(describe_auth_error)?;
            let url = login.url().to_string();
            let _ = tx.send(LoginMsg::BrowserUrl(url.clone()));
            if let Err(e) = msa::open_browser(&url) {
                let _ = tx.send(LoginMsg::Status(format!(
                    "自动打开浏览器失败：{}。请手动复制上方链接。",
                    e
                )));
            }
            let tokens = login
                .wait_cancellable(&http, client_id, Duration::from_secs(300), &cancel)
                .map_err(describe_auth_error)?;
            finish_login(&http, &tokens, &tx)
        });
    }

    /// 设备码：让玩家在任意设备上输入 8 位码，适合浏览器打不开回环地址的机器。
    fn start_login_device(&mut self) {
        if self.login.is_none() {
            return;
        }
        let client_id = match auth::client_id() {
            Ok(id) => id,
            Err(e) => {
                logging::warn(describe_auth_error(e));
                return;
            }
        };

        self.spawn_login(move |tx, cancel| {
            let http = auth::CurlHttp;
            let code = msa::request_device_code(&http, client_id).map_err(describe_auth_error)?;
            let _ = tx.send(LoginMsg::DeviceCode {
                uri: code.verification_uri.clone(),
                code: code.user_code.clone(),
                message: code.message.clone(),
            });
            let tokens = msa::wait_for_device_code_cancellable(&http, client_id, &code, &cancel)
                .map_err(describe_auth_error)?;
            finish_login(&http, &tokens, &tx)
        });
    }

    /// 轮询登录线程。
    fn poll_login(&mut self) {
        let mut done = None;
        {
            let Some(login) = self.login.as_mut() else {
                return;
            };
            let Some(rx) = &login.rx else { return };

            while let Ok(msg) = rx.try_recv() {
                match msg {
                    LoginMsg::DeviceCode { uri, code, message } => {
                        // 点了「设备码登录」之后，玩家本来就得自己做两件事：
                        // 打开那个网址、把码抄进去。两件都替他做了——尤其是抄码，
                        // 八位大小写混排，手输入错一次就要从头再来。
                        login.device_copied = aicraft_core::clipboard::copy(&code).is_ok();
                        // 那个地址是服务器给的。不是微软自己的登录页就只显示不打开：
                        // 替玩家按下回车，等于是把一个不认识的网站直接摆到眼前。
                        login.device_opened = msa::looks_like_microsoft_login(&uri)
                            && msa::open_browser(&uri).is_ok();
                        login.device_code = Some((uri, code));
                        login.device_message = message;
                        login.status = if login.device_opened {
                            "浏览器已打开，请在页面中确认…".to_string()
                        } else {
                            "请在浏览器中完成授权…".to_string()
                        };
                    }
                    LoginMsg::BrowserUrl(url) => {
                        login.browser_url = Some(url);
                        login.status = "请在浏览器中完成授权…".to_string();
                    }
                    LoginMsg::Status(text) => login.status = text,
                    LoginMsg::Phase(phase) => {
                        login.phase = Some(phase);
                        login.status = phase.label().to_string();
                    }
                    LoginMsg::Done(result) => done = Some(result),
                }
            }
        }

        let Some(result) = done else { return };
        if let Some(login) = self.login.as_mut() {
            login.busy = false;
            login.rx = None;
        }

        match result {
            Ok(account) => {
                let name = account.username.clone();
                self.username = name.clone();
                // 离线名字是玩家自己填的，登录正版不替它改名。
                self.account = Some(account.to_account());
                // 账号文件是 `finish_login` 在后台线程里写的，内存里这份还是
                // 启动时读的旧列表。不重读的话，界面上虽然显示「正版：名字」，
                // 列表里却没有这一条 —— 头像队列按 `accounts` 遍历，于是
                // 正版账号永远等不到自己的脸；再删掉任意一个账号，保存时
                // 还会把这份陈旧列表整个写回去，把刚登录的账号一起抹掉。
                self.accounts = AccountStore::load_or_default(&store::default_path());
                logging::info(format!("已登录正版账号 {}", name));
                self.login = None;
                self.persist_settings_quietly();
            }
            Err(e) => {
                if let Some(login) = self.login.as_mut() {
                    if login.cancelled {
                        // 玩家自己按的取消，不该留一行红字教训他。
                        login.status = "已取消登录".to_string();
                        login.error = None;
                    } else {
                        login.error = Some(e);
                        login.status.clear();
                    }
                }
            }
        }
    }

    /// 账户页。
    ///
    /// 一个入口管两件事：离线名字与正版登录。左边两个分区，右边是内容；
    /// 和「管理」一样整页盖住主界面（含主导航与标题栏以下的全部）。
    fn account_page(&mut self, ui: &mut egui::Ui, busy: bool) {
        let mut action: Option<AccountAction> = None;
        let mut copy: Option<String> = None;

        // 页头先落位，卡片等它到位之后再依次浮上来 —— 和版本列表、
        // 目录列表用的是同一套节奏，换页时整块界面的呼吸才对得上。
        let head = theme::head_elapsed(&mut self.account_slide_at, self.settings.animate_ui, ui.ctx());
        let drop = theme::drop_progress(head);
        let reveal = theme::row_reveal_elapsed(
            &mut self.account_reveal_at,
            self.settings.animate_ui,
            ui.ctx(),
            theme::ROW_REVEAL_DELAY,
        );

        // 整页先铺一层正文底色：左栏收窄、退场淡出的那几帧，栏外露出的地方
        // 若还是底下那块界面，看着就像页面上破了个洞。
        //
        // 用 available_rect 而不是 max_rect：max_rect 是整块窗口，连标题栏
        // 一起盖住，顶上那条牌子和窗口按钮会凭空消失。
        let page_rect = ui.available_rect_before_wrap();
        ui.painter().rect_filled(page_rect, 0.0, theme::bg_bottom());

        // 左栏不交给 Panel：它的宽度每帧都可能不同（进页 146→178、退场 178→146），
        // 这里按这一帧的宽度先占出一条，底板与内容的淡入淡出交给 `account_page_nav`。
        let nav_shape = self.account_nav_shape(ui.ctx());

        // 左右两块之间不留 item_spacing：左栏换宽度时那一线空隙也会跟着抖。
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.horizontal_top(|ui| {
            let (bar, _) = ui.allocate_exact_size(
                Vec2::new(nav_shape.width, ui.available_height()),
                egui::Sense::hover(),
            );
            theme::account_page_nav(ui, bar, nav_shape.content_alpha, |ui| {
                if ui
                    .add(egui::Button::new(
                        RichText::new("‹ 返回").size(12.5).color(theme::TEXT_WEAK),
                    ))
                    .clicked()
                {
                    aicraft_core::audit::action("账户：返回主界面");
                    action = Some(AccountAction::Close);
                }
                ui.add_space(10.0);

                let (shown_name, shown_kind) = match self.current_account_label() {
                    Some((name, kind)) => (name, kind.to_string()),
                    None => ("未配置".to_string(), String::new()),
                };
                let skin = self
                    .account
                    .as_ref()
                    .and_then(|a| self.skin_tex.get(&a.uuid).cloned());

                // 第一项就是「已保存账户」：头像和名字直接说明现在用的是哪个号，
                // 和下面三个页签并在一栏，不必再在栏底重复一遍。
                let on_list = self.account_section == AccountSection::List;
                let highlight = theme::NavHighlight::begin(ui);
                let saved = theme::account_item(ui, &shown_name, &shown_kind, skin.as_ref(), on_list);
                highlight.row(saved.rect, on_list);
                if saved.clicked() {
                    self.account_section = AccountSection::List;
                    aicraft_core::audit::detail("账户：切到已保存账户");
                    self.start_account_anim();
                }
                ui.add_space(2.0);
                for section in AccountSection::ALL {
                    let selected = self.account_section == section;
                    let response = theme::nav_item(ui, section.label(), selected, false);
                    highlight.row(response.rect, selected);
                    if response.clicked() {
                        self.account_section = section;
                        aicraft_core::audit::detail(format!("账户：切到「{}」", section.label()));
                        self.start_account_anim();
                    }
                    ui.add_space(2.0);
                }
                highlight.finish(
                    ui,
                    egui::Id::unique(egui::IdSalt::new("account-nav-highlight")),
                    self.settings.animate_ui,
                );

            });

            egui::CentralPanel::default()
            .frame(
                // 同上：这一页整块已经在外面铺过一层，再填一次就是两层。
                egui::Frame::NONE
                    .inner_margin(egui::Margin::symmetric(22, 20)),
            )
            .show(ui, |ui| {
                // 退场时右栏跟着左栏文字一起淡出：底色已经在上面按不透明铺过，
                // 这一句只管右栏内容（左栏底板自己保持实心，只淡内容，见 `account_page_nav`）。
                if self.account_closing {
                    ui.set_opacity(nav_shape.content_alpha);
                }
                match self.account_section {
                    AccountSection::List => {
                        theme::title_drop(ui, drop, |ui| {
                            ui.label(RichText::new("已保存账户").size(17.0).strong());
                            if let Some(err) = self.refresh_error.clone() {
                                ui.add_space(6.0);
                                ui.label(RichText::new(err).size(11.0).color(theme::DANGER));
                            }
                            if let Some(warning) = self.store_warning.clone() {
                                ui.add_space(6.0);
                                ui.label(RichText::new(warning).size(11.0).color(theme::DANGER));
                                // 只报警不给出口，玩家就只能去文件夹里删文件。
                                // 上一次可能因为文件正被占着没挪成，这里再试一次。
                                ui.add_space(4.0);
                                if ui
                                    .button(RichText::new("备份并重新开始").size(11.0))
                                    .clicked()
                                {
                                    self.restart_accounts_store();
                                }
                            }
                        });
                        ui.add_space(12.0);

                        if self.accounts.accounts.is_empty() {
                            theme::reveal_row(ui, 0, reveal, |ui| {
                                theme::card().show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.label(RichText::new("暂无账号").size(13.0).strong());
                                    ui.add_space(4.0);
                                    ui.label(
                                        RichText::new(
                                            "在左侧「离线账户」中输入名称即可开始游戏；如有微软或皮肤站账号，也可在该页登录。",
                                        )
                                        .size(11.0)
                                        .color(theme::TEXT_WEAK),
                                    );
                                });
                            });
                        } else {
                            // 整份账号克隆一份出来：卡片要一边读账号、一边改
                            // 自己的衣柜状态，借用同一个 self 会打架。令牌也就
                            // 几百字节，几张卡片的成本不值一提。
                            let rows: Vec<(StoredAccount, Option<egui::TextureHandle>)> = self
                                .accounts
                                .accounts
                                .iter()
                                .map(|a| (a.clone(), self.skin_tex.get(&a.uuid).cloned()))
                                .collect();
                            let current_uuid = self.account.as_ref().map(|a| a.uuid.clone());
                            let ctx = ui.ctx().clone();
                            // 离线卡片展开区内嵌的皮肤面板按磁盘上的配置回填，
                            // 与「离线账户」页的面板是同一个目录、不同的面板实例。
                            let offline_skin_dir = aicraft_core::settings::accounts_dir();
                            // 卡片上按下的每一颗按钮都先记下来，出了滚动区再动
                            // self —— 闭包里拿不到第二份可变的 self。
                            let mut wanted: Vec<(wardrobe::Action, StoredAccount)> = Vec::new();
                            egui::ScrollArea::vertical()
                                .id_salt("account-cards")
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    for (index, (account, skin)) in rows.iter().enumerate() {
                                        let selected =
                                            current_uuid.as_deref() == Some(account.uuid.as_str());
                                        // 逐张浮上来：第一张先动，后面的依次跟上，
                                        // 和版本列表、目录列表是同一套节奏。
                                        let picked = theme::reveal_row(ui, index, reveal, |ui| {
                                            wardrobe::card(
                                                ui,
                                                &ctx,
                                                &mut self.wardrobe,
                                                wardrobe::Row {
                                                    uuid: &account.uuid,
                                                    name: &account.name,
                                                    kind: account_kind_title(account),
                                                    selected,
                                                    can_refresh: account.can_refresh(),
                                                    // 转圈只画在真在刷的那一张上。
                                                    refreshing: self
                                                        .refresh_uuid
                                                        .as_deref()
                                                        .map(|u| u == account.uuid.as_str())
                                                        .unwrap_or(false),
                                                    editable: wardrobe::not_editable(account)
                                                        .is_none(),
                                                    skin: skin.as_ref(),
                                                    offline: account.offline,
                                                },
                                                busy,
                                                Some((
                                                    &mut self.offline_card_skin,
                                                    offline_skin_dir.as_path(),
                                                )),
                                            )
                                        });
                                        if let Some(picked) = picked {
                                            wanted.push((picked, account.clone()));
                                        }
                                        ui.add_space(8.0);
                                    }
                                });

                            for (wanted_action, account) in wanted {
                                let uuid = account.uuid.clone();
                                match wanted_action {
                                    wardrobe::Action::Use => {
                                        aicraft_core::audit::action(format!(
                                            "账户：切换到 {}",
                                            account.name
                                        ));
                                        action = Some(AccountAction::Switch(uuid));
                                    }
                                    wardrobe::Action::Toggle => {
                                        if self.wardrobe.is_expanded(&uuid) {
                                            self.wardrobe.collapse(&uuid);
                                        } else {
                                            self.wardrobe.expand(&uuid);
                                            aicraft_core::audit::detail(format!(
                                                "账户：展开 {}",
                                                account.name
                                            ));
                                            self.wardrobe.ensure(&account);
                                        }
                                    }
                                    wardrobe::Action::Refresh => {
                                        action = Some(AccountAction::Refresh(uuid));
                                    }
                                    wardrobe::Action::Remove => {
                                        aicraft_core::audit::action(format!(
                                            "账户：删除 {}",
                                            account.name
                                        ));
                                        action = Some(AccountAction::Remove(uuid));
                                    }
                                    wardrobe::Action::Pick => {
                                        self.pick_skin_for(&account);
                                    }
                                    wardrobe::Action::Retry => {
                                        // 只重读：没有令牌可续的账号，能做的就这一件。
                                        self.wardrobe.load(&account);
                                    }
                                    wardrobe::Action::RenewAndLoad => {
                                        // 令牌过期了：同一份旧令牌再送一遍没用，
                                        // 先换一张新的，换到了再拿它重读档案。
                                        self.start_refresh(&uuid, true);
                                    }
                                    wardrobe::Action::ResetSkin => {
                                        aicraft_core::audit::action(format!(
                                            "账户：{} 恢复默认皮肤",
                                            account.name
                                        ));
                                        self.wardrobe.reset_skin(&account);
                                    }
                                    wardrobe::Action::Cape(cape_id) => {
                                        aicraft_core::audit::action(format!(
                                            "账户：{} 换披风",
                                            account.name
                                        ));
                                        self.wardrobe.set_cape(&account, &cape_id);
                                    }
                                    wardrobe::Action::SaveTemplate => {
                                        match self.wardrobe.save_template(&account) {
                                            Ok(_) => {
                                                aicraft_core::audit::action(format!(
                                                    "账户：{} 把当前皮肤存进皮肤库",
                                                    account.name
                                                ));
                                                self.wardrobe.room(&uuid).note = Some((
                                                    "已存入皮肤库，点击即可换回。"
                                                        .to_string(),
                                                    false,
                                                ));
                                            }
                                            Err(e) => {
                                                logging::warn(format!("存皮肤模板失败：{}", e));
                                                self.wardrobe.room(&uuid).note =
                                                    Some((e, true));
                                            }
                                        }
                                    }
                                    wardrobe::Action::ApplyTemplate(id) => {
                                        aicraft_core::audit::action(format!(
                                            "账户：{} 换上皮肤库里的模板",
                                            account.name
                                        ));
                                        self.wardrobe.apply_template(&account, &id);
                                    }
                                    wardrobe::Action::PickEditImage => {
                                        self.pick_edit_image(&ctx);
                                    }
                                    wardrobe::Action::RemoveTemplate(id) => {
                                        if let Err(e) =
                                            self.wardrobe.remove_template(&uuid, &id)
                                        {
                                            logging::warn(format!("删皮肤模板失败：{}", e));
                                            self.wardrobe.room(&uuid).note = Some((e, true));
                                        }
                                    }
                                    wardrobe::Action::OfflineSkin(outcome) => {
                                        // 卡片展开区内嵌的离线皮肤面板：结果落回卡片
                                        // 专用的面板实例，草稿与「离线账户」页互不串台。
                                        self.apply_offline_skin_outcome(Some(outcome), &ctx, true);
                                    }
                                }
                            }
                        }
                    }
                    AccountSection::Offline => {
                        theme::title_drop(ui, drop, |ui| {
                            ui.label(RichText::new("离线账户").size(17.0).strong());
                        });
                        ui.add_space(12.0);

                        theme::reveal_row(ui, 0, reveal, |ui| {
                            theme::card().show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.label(RichText::new("玩家名").size(12.0).color(theme::TEXT_WEAK));
                                ui.add_space(4.0);
                                let mut resp = ui.add(
                                    egui::TextEdit::singleline(&mut self.account_draft)
                                        .hint_text("输入玩家名，游戏中将使用此名称")
                                        .desired_width(f32::INFINITY),
                                );
                                theme::input_menu(&mut resp, &mut self.account_draft, false);
                                ui.add_space(6.0);
                                if let Some(warning) = offline_name_warning(&self.account_draft) {
                                    ui.label(
                                        RichText::new(warning).size(11.0).color(theme::WARN),
                                    );
                                } else if self.account_draft.trim().is_empty() {
                                    // 空着什么都不说：输入框自己的 hint_text 已经写着
                                    // 「起个名字，进游戏就用它」了。
                                } else if self
                                    .account
                                    .as_ref()
                                    .map(|a| {
                                        // 只有「当前真的是个离线号、名字也对得上」
                                        // 才算正在用；挂着微软号时同名也不能这么说。
                                        a.access_token == "0".repeat(32)
                                            && a.username.trim() == self.account_draft.trim()
                                    })
                                    .unwrap_or(false)
                                {
                                    // 现在用的就是这个离线名字：不用再点一次。
                                    ui.label(
                                        RichText::new("当前使用此名称，启动游戏时将以此身份进入。")
                                            .size(11.0)
                                            .color(theme::accent_strong()),
                                    );
                                } else {
                                    ui.label(
                                        RichText::new("点击「使用」后，启动游戏时将以此名称进入。")
                                            .size(11.0)
                                            .color(theme::TEXT_FAINT),
                                    );
                                }
                                ui.add_space(10.0);
                                if theme::dialog_primary_button(
                                    ui,
                                    "使用",
                                    offline_name_usable(&self.account_draft) && !busy,
                                    92.0,
                                )
                                .clicked()
                                {
                                    aicraft_core::audit::action("账户：用这个离线名字");
                                    action = Some(AccountAction::SaveName);
                                }
                            });
                        });
                        ui.add_space(12.0);

                        // 离线皮肤：来源、预览与保存。面板按草稿里的玩家名派生
                        // 离线 UUID，和点「使用」后落盘的账号是同一个。
                        let accounts_dir = aicraft_core::settings::accounts_dir();
                        let target = {
                            let name = self.account_draft.trim();
                            if name.is_empty() {
                                None
                            } else {
                                Some((aicraft_core::launch::offline_uuid(name), name.to_string()))
                            }
                        };
                        let ctx = ui.ctx().clone();
                        let mut offline_outcome: Option<offline_skin_ui::Outcome> = None;
                        egui::ScrollArea::vertical()
                            .id_salt("offline-skin-scroll")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                theme::reveal_row(ui, 1, reveal, |ui| {
                                    offline_outcome = self.offline_skin.ui(
                                        ui,
                                        &ctx,
                                        &accounts_dir,
                                        target.as_ref().map(|(u, n)| (u.as_str(), n.as_str())),
                                    );
                                });
                            });
                        self.apply_offline_skin_outcome(offline_outcome, &ctx, false);
                    }
                    AccountSection::ThirdParty => {
                        theme::title_drop(ui, drop, |ui| {
                            ui.label(RichText::new("第三方登录").size(17.0).strong());
                        });
                        ui.add_space(12.0);

                        theme::reveal_row(ui, 0, reveal, |ui| {
                            theme::card().show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                if let Some(root) = self.account.as_ref().and_then(|a| a.api_root.as_ref()) {
                                    ui.horizontal(|ui| {
                                        theme::status_dot(ui, theme::accent_fill());
                                        ui.label(
                                            RichText::new(
                                                self.account
                                                    .as_ref()
                                                    .map(|a| a.username.clone())
                                                    .unwrap_or_default(),
                                            )
                                            .size(13.5)
                                            .strong()
                                            .color(theme::TEXT),
                                        );
                                        ui.label(
                                            RichText::new("本次将使用它启动")
                                                .size(11.0)
                                                .color(theme::TEXT_FAINT),
                                        );
                                    });
                                    ui.add_space(2.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(root.clone())
                                                .size(11.0)
                                                .color(theme::TEXT_WEAK),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(root.clone());
                                    ui.add_space(10.0);
                                }
                                ui.label(
                                    RichText::new("认证服务器")
                                        .size(12.0)
                                        .color(theme::TEXT_WEAK),
                                );
                                ui.add_space(4.0);
                                let mut resp = ui.add(
                                    egui::TextEdit::singleline(&mut self.third_root)
                                        .hint_text("https://littleskin.cn/api/yggdrasil")
                                        .desired_width(f32::INFINITY),
                                );
                                theme::input_menu(&mut resp, &mut self.third_root, false);
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new("账号").size(12.0).color(theme::TEXT_WEAK),
                                );
                                ui.add_space(4.0);
                                let mut resp = ui.add(
                                    egui::TextEdit::singleline(&mut self.third_user)
                                        .hint_text("邮箱或用户名")
                                        .desired_width(f32::INFINITY),
                                );
                                theme::input_menu(&mut resp, &mut self.third_user, false);
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new("密码").size(12.0).color(theme::TEXT_WEAK),
                                );
                                ui.add_space(4.0);
                                let mut resp = ui.add(
                                    egui::TextEdit::singleline(&mut self.third_pass)
                                        .password(true)
                                        .hint_text("仅用于本次登录，不会保存")
                                        .desired_width(f32::INFINITY),
                                );
                                // 密码框不给剪切/复制，和 egui 自己按键处理时的做法一致。
                                theme::input_menu(&mut resp, &mut self.third_pass, true);
                                if let Some(err) = &self.third_error {
                                    ui.add_space(6.0);
                                    ui.label(RichText::new(err.clone()).size(11.0).color(theme::DANGER));
                                }
                                ui.add_space(10.0);
                                let ready = !self.third_root.trim().is_empty()
                                    && !self.third_user.trim().is_empty()
                                    && !self.third_pass.is_empty()
                                    && !busy;
                                if theme::dialog_primary_button(ui, "登录", ready, 92.0).clicked() {
                                    aicraft_core::audit::action(format!(
                                        "账户：用 {} 登录外置账号 {}",
                                        self.third_root.trim(),
                                        self.third_user.trim()
                                    ));
                                    action = Some(AccountAction::AddThirdParty);
                                }
                            });
                        });
                    }
                    AccountSection::Official => {
                        theme::title_drop(ui, drop, |ui| {
                            ui.label(RichText::new("微软账户").size(17.0).strong());
                        });
                        ui.add_space(12.0);

                        // 两条路互不排斥：账号本来就是一个列表，谁在用只是
                        // 一个指针。第三方账号在用时登录正版，会把它留在列表里
                        // 并切过去，不需要先删掉谁。
                        if let Some(root) = self.account.as_ref().and_then(|a| a.api_root.as_ref())
                        {
                            ui.add_space(10.0);
                            ui.label(
                                RichText::new(format!(
                                    "当前使用的是第三方账号（{}）。登录正版仅将其保存在列表中并切换过去，可随时切回。",
                                    root
                                ))
                                .size(11.0)
                                .color(theme::TEXT_WEAK),
                            );
                        }

                        theme::reveal_row(ui, 0, reveal, |ui| {
                            // 这一块不再套卡片：三颗按钮自己就够撑起版面，
                            // 外面再包一层白底反而把它们压成一排小方块。
                            ui.scope(|ui| {
                                ui.set_min_width(ui.available_width());
                                let running = self.login.as_ref().map(|l| l.busy).unwrap_or(false);
                                if let Some(login) = self.login.as_mut() {
                                    if !login.status.is_empty() {
                                        ui.horizontal(|ui| {
                                            if login.busy {
                                                ui.spinner();
                                            }
                                            ui.label(RichText::new(login.status.clone()).size(12.0));
                                        });
                                    }
                                    // 换令牌这四跳是有确定顺序的，能算比例就别转圈：
                                    // 玩家看得见「第 2 / 4 步」，才知道它是慢还是卡住了。
                                    if let Some(phase) = login.phase {
                                        ui.add_space(4.0);
                                        ui.add(
                                            egui::ProgressBar::new(
                                                phase.index() as f32
                                                    / aicraft_core::auth::LoginPhase::TOTAL as f32,
                                            )
                                            .desired_width(ui.available_width())
                                            .text(format!(
                                                "第 {} / {} 步",
                                                phase.index(),
                                                aicraft_core::auth::LoginPhase::TOTAL
                                            )),
                                        );
                                    }
                                    if let Some((uri, code)) = &login.device_code {
                                        ui.add_space(6.0);
                                        // 浏览器和剪贴板都已经自动处理过，这里只剩「告诉玩家现在该干嘛」。
                                        // 自动打开失败才退回「点这个链接」。
                                        if login.device_opened {
                                            ui.label(
                                                RichText::new("请在浏览器中输入以下代码：")
                                                    .size(11.0)
                                                    .color(theme::TEXT_WEAK),
                                            );
                                        } else {
                                            ui.label(
                                                RichText::new("浏览器未自动打开，请手动访问：")
                                                    .size(11.0)
                                                    .color(theme::TEXT_WEAK),
                                            );
                                            if ui.link(uri.clone()).clicked() {
                                                // 这里仍然过 open_browser 那关（只认 https），
                                                // 玩家自己点的就不必再限域名。
                                                let _ = msa::open_browser(uri);
                                            }
                                        }
                                        theme::inset().show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new(code.clone())
                                                        .monospace()
                                                        .size(22.0)
                                                        .strong()
                                                        .color(theme::accent_fill()),
                                                );
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(egui::Align::Center),
                                                    |ui| {
                                                        if ui.button("复制").clicked() {
                                                            copy = Some(code.clone());
                                                        }
                                                        if login.device_copied {
                                                            ui.label(
                                                                RichText::new("已复制，可直接粘贴")
                                                                    .size(10.5)
                                                                    .color(theme::TEXT_FAINT),
                                                            );
                                                        }
                                                    },
                                                );
                                            });
                                        });
                                        if !login.device_message.is_empty() {
                                            ui.label(
                                                RichText::new(login.device_message.clone())
                                                    .size(10.5)
                                                    .color(theme::TEXT_WEAK),
                                            );
                                        }
                                    }
                                    if login.browser_url.is_some()
                                        && ui.link("浏览器未自动打开，点击此处重新打开").clicked()
                                    {
                                        action = Some(AccountAction::ReopenBrowser);
                                    }
                                    // 等回调是分钟级的、设备码能等十几分钟。
                                    // 一直不给退路的话，玩家只能把整个启动器关掉。
                                    if login.busy {
                                        ui.add_space(6.0);
                                        if ui.link("取消这次登录").clicked() {
                                            action = Some(AccountAction::CancelLogin);
                                        }
                                    }
                                    if let Some(err) = &login.error {
                                        ui.add_space(4.0);
                                        ui.label(
                                            RichText::new(err.clone()).size(11.0).color(theme::DANGER),
                                        );
                                    }
                                }
                                ui.add_space(8.0);
                                // 三枚并排、等宽：登录两条路 + 一个「还没有账号」的出口。
                                // 都是白底，鼠标放上去才变绿——这页一进来不该有哪个「更该点」。
                                // 宽度按整行均分：定宽会让三颗挤在左边、右边空一大块。
                                const SLOT_GAP: f32 = 10.0;
                                let slot = ((ui.available_width() - SLOT_GAP * 2.0) / 3.0)
                                    .max(72.0);
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = SLOT_GAP;
                                    if theme::hover_green_button(
                                        ui,
                                        "浏览器登录",
                                        !running && !busy,
                                        slot,
                                    )
                                    .clicked()
                                    {
                                        aicraft_core::audit::action("账户：正版登录（浏览器）");
                                        action = Some(AccountAction::Browser);
                                    }
                                    if theme::hover_green_button(
                                        ui,
                                        "设备码登录",
                                        !running && !busy,
                                        slot,
                                    )
                                    .clicked()
                                    {
                                        aicraft_core::audit::action("账户：正版登录（设备码）");
                                        action = Some(AccountAction::Device);
                                    }
                                    if theme::hover_green_button(ui, "购买正版", !busy, slot).clicked() {
                                        aicraft_core::audit::action("账户：打开正版购买页");
                                        action = Some(AccountAction::Buy);
                                    }
                                });
                            });
                        });
                    }
                }
            });
        });

        if let Some(text) = copy {
            ui.ctx().copy_text(text);
        }

        match action {
            Some(AccountAction::Switch(uuid)) => {
                self.switch_account(&uuid);
            }
            Some(AccountAction::Remove(uuid)) => {
                if let Some(found) = self.accounts.accounts.iter().find(|a| a.uuid == uuid) {
                    self.pending_account_remove = Some((found.uuid.clone(), found.name.clone()));
                }
            }
            Some(AccountAction::Refresh(uuid)) => {
                self.start_refresh(&uuid, false);
            }
            Some(AccountAction::SaveName) => {
                let name = self.account_draft.trim().to_string();
                if offline_name_usable(&name) {
                    // 这一页只负责「把号登进来」：名字进来就直接进账号列表，
                    // 管理动作（删除、皮肤）都在「已保存账户」那张卡片里。
                    // 同一个名字算出同一个 UUID，反复来不会堆出重名条目。
                    let stored = StoredAccount::offline(&name);
                    logging::info(format!("离线账户 {}", name));
                    // 先写盘、再改内存：反过来的话，写盘失败时界面会显示一个
                    // 磁盘上并不存在的账号（`edit_accounts` 的文档就是这么承诺的）。
                    // 所以 `username` 与 `offline_name` 也挪到保存成功之后。
                    let added = stored.clone();
                    let saved_ok = self.edit_accounts(|saved| {
                        saved.upsert(added);
                        Ok(())
                    });
                    if !saved_ok {
                        // 账号没进列表，就别把它当当前账号：否则这一局能用，
                        // 重启之后它又不见了，玩家会以为账号被吞了。
                        return;
                    }
                    self.username = stored.name.clone();
                    self.settings.offline_name = stored.name.clone();
                    self.account = Some(stored.to_account());
                    self.persist_settings_quietly();
                }
            }
            Some(AccountAction::AddThirdParty) => {
                let root = self.third_root.trim().to_string();
                let user = self.third_user.trim().to_string();
                let pass = std::mem::take(&mut self.third_pass);
                self.third_error = None;
                let mirror = self
                    .settings
                    .mirror
                    .resolved(aicraft_core::settings::ProbeKind::Version)
                    == aicraft_core::Mirror::Bmclapi;
                self.spawn_task("正在登录第三方账户…".to_string(), move |tx| {
                    let result = (|| -> Result<aicraft_core::auth::yggdrasil::Session, String> {
                        let root = aicraft_core::auth::yggdrasil::normalize_api_root(&root)?;
                        // 先把 authlib-injector 下好：登录成功却发现少了它，
                        // 玩家点启动时才报错，比现在报更难受。
                        aicraft_core::auth::yggdrasil::ensure_injector(
                            &aicraft_core::settings::accounts_dir(),
                            mirror,
                        )?;
                        let session = aicraft_core::auth::yggdrasil::authenticate(
                            &aicraft_core::auth::CurlHttp,
                            &root,
                            &user,
                            &pass,
                        )
                        .map_err(describe_auth_error)?;
                        Ok(session)
                    })();
                    let _ = tx.send(TaskMsg::ThirdParty(result));
                    Ok(())
                });
            }
            Some(AccountAction::Browser) => {
                self.account_section = AccountSection::Official;
                self.open_login();
                self.start_login_browser();
            }
            Some(AccountAction::Device) => {
                self.account_section = AccountSection::Official;
                self.open_login();
                self.start_login_device();
            }
            Some(AccountAction::Buy) => {
                open_external_url("https://www.minecraft.net/zh-hans/store/minecraft-java-bedrock-edition-pc");
            }
            Some(AccountAction::ReopenBrowser) => {
                if let Some(url) = self.login.as_ref().and_then(|l| l.browser_url.clone()) {
                    let _ = msa::open_browser(&url);
                }
            }
            Some(AccountAction::CancelLogin) => {
                if let Some(login) = self.login.as_mut() {
                    login.cancelled = true;
                    login.status = "正在取消…".to_string();
                    if let Some(token) = &login.cancel {
                        token.cancel();
                    }
                }
            }
            Some(AccountAction::Close) => {
                // 左栏先收到 146、文字淡出，收完才真的收起来（退场途中这一页还画着）。
                self.close_account();
            }
            None => {}
        }
    }

    /// 主界面上直接改的内存值也顺手落盘，免得重启后变回去。
    fn persist_settings_quietly(&mut self) {
        self.settings.clamp();
        if let Err(e) = self.settings.save(&settings_path()) {
            logging::warn(format!("保存设置失败: {}", e));
        }
    }

    /// 背景图现在该长什么样：文件在哪儿、多大、什么时候改过。
    ///
    /// 没设背景就是一个空记号，主循环据此把图摘掉。用着出厂那张时是内置
    /// 记号——它不落在磁盘上，内容跟着 exe 走，exe 没换就不用重解。
    fn wallpaper_stamp(&self) -> String {
        let name = self.settings.background_image.trim();
        if name.is_empty() {
            return String::new();
        }
        if name == aicraft_core::settings::DEFAULT_BACKGROUND_NAME {
            return wallpaper::DEFAULT_KEY.to_string();
        }
        wallpaper::file_key(&aicraft_core::settings::background_path())
    }

    /// 后台解背景图。
    ///
    /// 一张手机拍的 4000×3000 照片要解几百毫秒，直接放在界面线程上会把
    /// 第一帧卡住——玩家点完「选择图片」只看见窗口僵在那儿。所以读文件、
    /// 缩小、转像素全扔后台，回来再传显存。
    fn kick_off_wallpaper(&mut self, ctx: &egui::Context) {
        if self.wallpaper_rx.is_some() {
            return;
        }
        let stamp = self.wallpaper_stamp();
        if stamp.is_empty() {
            // 图被移走、或者设置里清空了：立刻退回不透明底色。
            if self.wallpaper.has_image() {
                self.wallpaper.clear();
                theme::set_wallpaper(false);
                ctx.request_repaint();
            }
            return;
        }
        if stamp == self.wallpaper.key() {
            return;
        }
        // 解码全交给 wallpaper::prepare：它先看缓存，缓存没有才读原图，
        // 顺便把缩好的那份留成缓存，下次启动就能省掉大半时间。
        let dir = aicraft_core::settings::data_dir();
        let (tx, rx) = mpsc::channel();
        self.wallpaper_rx = Some(rx);
        std::thread::spawn(move || {
            let result = wallpaper::prepare(&dir, &stamp);
            let _ = tx.send((stamp, result));
        });
    }

    /// 启动那一下把背景图直接装好，不等后台线程。
    ///
    /// eframe 会先藏起窗口、等第一帧画完再显示，所以只要这一帧里就有图，
    /// 玩家看到的就是「打开即到位」，没有白底一闪。缓存命中时这里是
    /// 二十毫秒；第一次遇到一张大图会是几百毫秒，但只此一次。
    fn load_wallpaper_now(&mut self, ctx: &egui::Context) {
        let stamp = self.wallpaper_stamp();
        if stamp.is_empty() {
            return;
        }
        let dir = aicraft_core::settings::data_dir();
        match wallpaper::prepare(&dir, &stamp) {
            Ok(image) => {
                self.wallpaper.install(ctx, &stamp, image);
                theme::set_wallpaper(true);
            }
            Err(message) => {
                // 装不上就先让界面退回不透明底色，提示留给后台那条路去报，
                // 免得启动时一闪而过的错误横幅把人吓一跳。
                logging::warn(format!("背景图没装上：{}", message));
                self.wallpaper_note = Some(message);
                self.wallpaper.clear();
                theme::set_wallpaper(false);
            }
        }
    }

    /// 收后台解好的背景图，传上显存。
    fn poll_wallpaper(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.wallpaper_rx.take() else {
            return;
        };
        match rx.try_recv() {
            Ok((stamp, result)) => {
                // 解码这几百毫秒里玩家可能又换了一张：记号对不上就丢掉这次结果，
                // 下一帧会按新的文件重新解一遍。
                if stamp == self.wallpaper_stamp() {
                    match result {
                        Ok(image) => {
                            self.wallpaper.install(ctx, &stamp, image);
                            theme::set_wallpaper(true);
                            self.wallpaper_note = None;
                        }
                        Err(message) => {
                            logging::warn(format!("背景图没装上：{}", message));
                            self.wallpaper_note = Some(message);
                            self.wallpaper.clear();
                            theme::set_wallpaper(false);
                        }
                    }
                }
                ctx.request_repaint();
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => self.wallpaper_rx = Some(rx),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {}
        }
    }

    /// 挑一张图当背景：选好了就拷进数据目录，原图移走也不影响。
    ///
    /// 拷贝而不是记住原路径：玩家的图多半在桌面或下载文件夹里，过两天
    /// 就顺手删了；那时候启动器只剩一块灰底，谁也不知道是图没了还是坏了。
    fn pick_wallpaper(&mut self) {
        let start = PathBuf::from(&self.game_dir);
        let start = if start.is_dir() {
            start
        } else {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
        };
        let picked = match pick_image_blocking(&start) {
            Ok(Some(path)) => path,
            Ok(None) => return,
            Err(e) => {
                logging::warn(format!("打开背景图选择框失败：{}", e));
                self.wallpaper_note = Some(format!("无法打开选择框：{}", e));
                return;
            }
        };
        let target = aicraft_core::settings::background_path();
        if let Some(parent) = target.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            logging::warn(format!("建数据目录失败：{}", e));
            self.wallpaper_note = Some(format!("无法写入数据目录：{}", e));
            return;
        }
        if let Err(e) = std::fs::copy(&picked, &target) {
            logging::warn(format!("拷贝背景图失败：{}", e));
            self.wallpaper_note = Some(format!("无法复制这张图片：{}", e));
            return;
        }
        let name = picked
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        self.settings.background_image = name;
        self.settings.clamp();
        self.persist_settings_quietly();
    }

    /// 换回出厂那张壁纸：拷进来的图删掉，名字改回默认。
    ///
    /// 图本身在 exe 里，删掉数据目录那份就够——留着它反倒会让下次启动
    /// 把玩家的旧图又读回来。
    fn restore_default_wallpaper(&mut self) {
        let path = aicraft_core::settings::background_path();
        if let Err(e) = std::fs::remove_file(&path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            logging::warn(format!("删背景图失败：{}", e));
        }
        self.settings.background_image =
            aicraft_core::settings::DEFAULT_BACKGROUND_NAME.to_string();
        self.wallpaper_note = None;
        self.persist_settings_quietly();
    }

    /// 摘掉背景图：文件删掉，设置里也清空。
    fn clear_wallpaper(&mut self) {
        let path = aicraft_core::settings::background_path();
        if let Err(e) = std::fs::remove_file(&path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            logging::warn(format!("删背景图失败：{}", e));
        }
        self.settings.background_image.clear();
        self.persist_settings_quietly();
    }

    /// 导出日志：先让用户挑保存位置，挑好了才把内容写过去。
    ///
    /// 保存框会阻塞它所在的线程，所以和选游戏目录一样扔到后台线程；
    /// 结果经 `export_rx` 回到主线程再落盘。
    fn export_log(&mut self) {
        if self.export_rx.is_some() {
            return;
        }
        let (stamp, _) = now_local();
        let name = format!("launcher-{}.log", stamp);
        let initial = aicraft_core::settings::suggested_export_dir();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let result = pick_save_blocking(
                &initial,
                &name,
                "导出日志",
                "日志文件 (*.log)|*.log|文本文件 (*.txt)|*.txt|所有文件 (*.*)|*.*",
                "log",
            );
            let _ = tx.send(result);
        });
        self.export_rx = Some(rx);
    }

    /// 收「另存为」对话框的结果，选中了就写文件。
    fn poll_export_pick(&mut self) {
        let Some(rx) = self.export_rx.take() else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(Some(path))) => match self.export_pack.take() {
                Some(job) => self.start_export(job, path),
                None => self.save_log_to(&path),
            },
            Ok(Ok(None)) => {
                // 玩家在保存框上点了取消：整合包就不导了，日志导出本来也不用留话。
                if self.export_pack.take().is_some()
                    && let Some(state) = self.manage.as_mut() {
                    state.exporting = None;
                }
            }
            Ok(Err(message)) => {
                if self.export_pack.take().is_some()
                    && let Some(state) = self.manage.as_mut() {
                    state.exporting = None;
                    state.export_notice = Some((format!("导出失败：{}", message), false));
                }
                logging::warn(format!("保存对话框失败: {}", message));
            }
            Err(TryRecvError::Empty) => self.export_rx = Some(rx),
            Err(TryRecvError::Disconnected) => {}
        }
    }

    /// 导出整合包第一步：先让玩家挑存到哪，挑好了才动手打包。
    ///
    /// 顺序反过来（先打包再问存哪）也行，但那样玩家等完一长串进度才
    /// 发现位置不合适；先问位置，后面的时间都在干实事。
    fn choose_export_path(
        &mut self,
        format: aicraft_core::packexport::ExportFormat,
        name: &str,
        version: &str,
        include: &[String],
    ) {
        if self.export_rx.is_some() {
            return;
        }
        let Some(state) = self.manage.as_ref() else {
            return;
        };
        let instance = state.version.clone();
        if let Some(state) = self.manage.as_mut() {
            state.export = None;
            state.exporting = Some("请选择保存位置…".to_string());
            state.export_notice = None;
        }

        // 文件名先按「名字-版本」拼一份，玩家在对话框里还能改。
        let stem = if version.trim().is_empty() {
            name.to_string()
        } else {
            format!("{}-{}", name, version)
        };
        let file_name = format!(
            "{}.{}",
            sanitize_file_name(&stem, "整合包"),
            format.extension()
        );
        let initial = aicraft_core::settings::suggested_export_dir();
        let filter = format!(
            "{} (*.{})|*.{}|所有文件 (*.*)|*.*",
            format.label(),
            format.extension(),
            format.extension()
        );
        let ext = format.extension().to_string();
        let title = format!("导出{}", format.label());

        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let result = pick_save_blocking(&initial, &file_name, &title, &filter, &ext);
            let _ = tx.send(result);
        });
        self.export_rx = Some(rx);
        self.export_pack = Some(ExportJob {
            instance,
            format,
            name: name.to_string(),
            version: version.to_string(),
            include: include.to_vec(),
        });
    }

    /// 位置定了，开一个后台任务真的打包。
    fn start_export(&mut self, job: ExportJob, dest: PathBuf) {
        let game_dir = PathBuf::from(&self.game_dir);
        if let Some(state) = self.manage.as_mut() {
            state.exporting = Some("正在打包…".to_string());
            state.export_notice = None;
        }
        let label = format!("正在导出 {}", job.name);
        // 打包几百兆要几十秒，底部那条进度面板上的「取消」得真能停下来：
        // 把这次导出的开关交给它，和下载、装加载器走同一个按钮。
        let cancel = aicraft_core::cancel::CancelToken::new();
        self.cancel_token = Some(cancel.clone());
        self.cancel_requested = false;
        // 导出按字节报，但总量要等扫完才知道，先别把上一次的字节数留着。
        self.download_bytes = None;
        self.download_progress = Some((0, 0, 0));
        self.loader_phase = None;
        self.speed_bps = 0.0;
        self.last_tick_at = None;
        self.last_tick_bytes = 0;
        self.spawn_task(label, move |tx| {
            let config = aicraft_core::packexport::ExportConfig {
                game_dir: &game_dir,
                instance: &job.instance,
                format: job.format,
                name: job.name.clone(),
                version: job.version.clone(),
                dest: &dest,
                resolve_downloads: true,
                include: &job.include,
                cancel: &cancel,
            };
            use aicraft_core::packexport::ExportProgress;
            let mut send_log = |line: &str| {
                let _ = tx.send(TaskMsg::Log(line.to_string()));
            };
            let progress = |ev: ExportProgress| {
                let msg = match ev {
                    ExportProgress::Stage(text) => TaskMsg::LoaderPhase(text),
                    // 打包没有字节进度可算，用文件数顶上去，至少让它动起来。
                    ExportProgress::File { done, total } => TaskMsg::LoaderTick {
                        done,
                        total,
                        bytes: 0,
                    },
                };
                let _ = tx.send(msg);
            };
            match aicraft_core::packexport::export_pack(&config, &progress, &mut send_log) {
                Ok(report) => {
                    let _ = tx.send(TaskMsg::Exported(Ok(report)));
                    Ok(())
                }
                Err(e) => {
                    let _ = tx.send(TaskMsg::Exported(Err(e.clone())));
                    Err(e)
                }
            }
        });
    }

    /// 把日志写进用户选定的文件，并在资源管理器里选中它。
    fn save_log_to(&mut self, path: &Path) {
        let version = self.selected_version().map(|v| v.name.clone());
        let text = log_text(
            &logging::entries(None),
            &self.settings,
            &self.game_dir,
            version.as_deref(),
        );
        if let Some(parent) = path.parent()
            && let Err(e) = std::fs::create_dir_all(parent) {
            logging::warn(format!("导出日志失败: 创建目录失败: {}", e));
            return;
        }
        match std::fs::write(path, &text) {
            Ok(()) => {
                let _ = aicraft_core::spawn::silent(aicraft_core::sysbin::windows_exe("explorer"))
                    .arg(format!("/select,{}", path.display()))
                    .spawn();
                logging::info(format!("日志已导出到 {}", path.display()));
            }
            Err(e) => logging::warn(format!("导出日志失败: {}（{}）", path.display(), e)),
        }
    }

    /// 首页只干一件事：选版本、按下启动。
    ///
    /// 版本列表不占版面——右下角启动按钮右边那颗三条杠按钮，鼠标上去就向上
    /// 弹出一列版本。这样首页左侧只剩「现在选的是谁、账号是谁」，一眼看完。
    fn home_page(&mut self, ui: &mut egui::Ui, busy: bool) {
        // 左上角一张小卡片，只把「当前版本」那一块裹住。
        //
        // 早先这里是一张撑满整块中央区的大卡片，把壁纸盖掉大半 —— 那张图是
        // 玩家自己挑的，不该被一块白底压在下面。现在卡片只裹住版本信息，
        // 其余版面全留给背景，右下角的启动按钮直接浮在图上。
        let intro = self.intro_now;
        ui.vertical(|ui| {
            // 版本卡片从上方落下来（负 y = 向上偏移，落回原位）。
            theme::intro_slide(ui, intro, egui::vec2(0.0, -VERSION_CARD_DROP), |ui| {
            let picked = self.selected_timeout();
            let current = picked
                .map(|i| self.versions[i].name.clone())
                .unwrap_or_else(|| "（尚未选择版本）".to_string());

            // 卡片是**一条定高的横条**：高度始终等于 VERSION_CARD_HEIGHT，
            // 只有宽度跟着名字走。
            //
            // 早先写成「宽 = max(高, 内容宽)」的正方形，结果换版本时卡片
            // 会跟着名字长短一起长高变矮 —— 版面上一个静止的方块忽大忽小，
            // 比右边留白更扎眼。高度锁死之后，短名字（`26.3`）是窄条、
            // 长名字（`涟漪之篇·如涟漪之所见`）才横向铺开，纵向纹丝不动。
            // 量宽度要按**最宽那一行**算：卡片里是两行（「当前版本」在上，
            // 名字 + 齿轮在下），只按名字量的话，标签会比卡片还宽、被裁掉。
            let name_galley = ui.painter().layout_no_wrap(
                current.clone(),
                egui::FontId::new(26.0, egui::FontFamily::Proportional),
                theme::TEXT,
            );
            let label_galley = ui.painter().layout_no_wrap(
                "当前版本".to_owned(),
                egui::FontId::new(12.0, egui::FontFamily::Proportional),
                theme::TEXT_WEAK,
            );
            let gear_w = if picked.is_some() { VERSION_CARD_GEAR_W } else { 0.0 };
            // 顶行是「标签在左、齿轮在右」，中间要留一道缝 —— 不留的话
            // 卡片宽度刚好等于两者之和，齿轮会贴着「本」字的最后一笔。
            let top_w = label_galley.size().x + VERSION_CARD_TOP_GAP + gear_w;
            let content_w = top_w.max(name_galley.size().x);
            // 高固定、宽随内容：内容窄时是窄条，内容宽了才横向铺开。
            let (card_rect, _) =
                ui.allocate_exact_size(version_card_size(content_w), egui::Sense::hover());
            theme::paint_glass_panel(ui.painter(), card_rect);

            // 标签推到左上角、齿轮推到右上角，中间整块留给名字。
            //
            // 原来三者排成一列（标签、齿轮、名字），整列居中之后名字被压在
            // 下半截 —— 视觉重心偏下。现在标签与齿轮各占一个上角，名字在
            // 卡片正中，四角留白对称，重心就回来了。
            let top = card_rect.top() + VERSION_CARD_TOP_INSET;
            // 高度先记下来：`galley` 吃所有权，之后就拿不到了。
            let label_h = label_galley.size().y;
            ui.painter().galley(
                egui::pos2(card_rect.left() + VERSION_CARD_PAD_X, top),
                label_galley,
                theme::TEXT_WEAK,
            );

            if let Some(index) = picked {
                let name = self.versions[index].name.clone();
                // 齿轮的方键比它画出来的图标大一圈（图标只占七成），
                // 直接按方键贴边的话，视觉上图标会离右沿比标签离左沿更远。
                // 这里把方键往外挪「那圈留白的一半」，两边看起来才一样近。
                let glyph_inset = VERSION_CARD_GEAR_SIDE * 0.15;
                let gear_rect = egui::Rect::from_min_size(
                    egui::pos2(
                        card_rect.right()
                            - VERSION_CARD_PAD_X
                            - VERSION_CARD_GEAR_SIDE
                            + glyph_inset,
                        top - glyph_inset,
                    ),
                    egui::Vec2::splat(VERSION_CARD_GEAR_SIDE),
                );
                let gear = ui
                    .scope_builder(egui::UiBuilder::new().max_rect(gear_rect), |ui| {
                        theme::gear_button_sized(ui, !busy, VERSION_CARD_GEAR_SIDE)
                    })
                    .inner;
                if gear.clicked() {
                    aicraft_core::audit::action(format!("首页：打开 {} 的管理页", name));
                    self.open_manage_from(&name, true);
                }
            }

            // 名字横向居中，纵向**在标签下方那块剩余空间里居中**。
            //
            // 「剩余空间」= 标签底边到卡片底边这一段。名字的视觉中心落在这段的
            // 中点上，上下两块空白才一样宽 —— 按整张卡片的中线摆会偏上，
            // 因为上面还压着一行标签。
            let name_area_top = top + label_h;
            let name_y = (name_area_top + card_rect.bottom()) * 0.5
                - name_galley.size().y * 0.5;
            ui.painter().galley(
                egui::pos2(card_rect.center().x - name_galley.size().x * 0.5, name_y),
                name_galley,
                theme::TEXT,
            );
            });

            // 右下角：先把剩余高度让出来，再在底部一条 52px 的横带里右对齐放按钮。
            // 不能直接用 Layout::BOTTOM 把按钮丢进剩余空间——那样按钮会被撑高，
            // 文字跟着底边走，看着是偏下的（实测偏移约 11px）。
            // `right_to_left` 里先加的在最右，所以三条杠排在启动按钮右边。
            let ready = !busy && self.selected.is_some();
            let band = 52.0;
            let remaining = ui.available_height();
            if remaining > band {
                ui.add_space(remaining - band);
            }
            // 启动进行中这条横带整块留空：菜单会让玩家以为自己还能换版本，
            // 换到一半的启动可没法改；「取消启动」也已经挪进弹窗里了。
            let launching = self.launch_view.is_some();
            // 右下角那两颗按钮从下方升上来（正 y = 起始位置更靠下）。
            let menu_anchor = theme::intro_slide(ui, intro, egui::vec2(0.0, BAND_RISE), |ui| {
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), band),
                    egui::Layout::right_to_left(egui::Align::Center),
                    |ui| {
                        if launching {
                            return ui.allocate_exact_size(
                                Vec2::new(264.0, band),
                                egui::Sense::hover(),
                            )
                            .1;
                        }
                        let menu = theme::menu_button(ui, self.version_menu_open);
                        ui.add_space(8.0);
                        if theme::launch_button(ui, ready, 264.0).clicked() {
                            aicraft_core::audit::action("首页：启动游戏");
                            self.start_launch();
                        }
                        menu
                    },
                )
                .inner
            });
            // 点一下钉住（这样不悬停也能翻列表），再点一下收回。
            // 启动中那条横带是空的，别拿它当菜单开关。
            if !launching {
                if menu_anchor.clicked() {
                    self.version_menu_open = !self.version_menu_open;
                }
                self.version_menu(ui, &menu_anchor);
            }
        });
    }

    /// 三条杠按钮上方的版本列表：鼠标停在按钮（或列表）上就开着，松手即收。
    ///
    /// 不用 `Popup::menu`，因为那是「点击才开」的语义；这里要的是悬停即展开。
    /// 收起判定没法只看按钮 `hovered()`——指针一移进列表，按钮就不 hovered 了，
    /// 列表会瞬间消失，所以额外记住上一帧列表占的矩形，指针在里面也算开着。
    fn version_menu(&mut self, ui: &mut egui::Ui, anchor: &egui::Response) {
        let pointer = ui.ctx().pointer_hover_pos();
        let in_popup = match (self.version_menu_rect, pointer) {
            (Some(rect), Some(pos)) => rect.expand(8.0).contains(pos),
            _ => false,
        };
        // 点开了之后（click 钉住）要能靠点别处 / Esc 收掉
        if self.version_menu_open && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.version_menu_open = false;
        }
        let clicked_elsewhere = self.version_menu_open
            && !anchor.hovered()
            && !in_popup
            && ui.input(|i| i.pointer.any_click());
        if clicked_elsewhere {
            self.version_menu_open = false;
        }

        let open = anchor.hovered() || in_popup || self.version_menu_open;

        let ctx = ui.ctx().clone();
        let area_id = anchor.id.with("home-version-menu");
        let anim_id = anchor.id.with("home-version-menu-anim");
        // 和按钮之间留一点空：卡片贴着按钮上沿会显得挤成一坨，
        // 松开几像素之后它才像浮在按钮上方、而不是按钮的一部分。
        // 间距不能超过下面 `rect.expand(8.0)` 那个悬停判定，否则指针从按钮
        // 移到卡片上时会经过一段「谁也不 hover」的死区，菜单会闪一下关掉。
        const GAP: f32 = 6.0;
        let pos = anchor.rect.right_top() - egui::Vec2::new(0.0, GAP);

        let mut clicked: Option<usize> = None;
        let layer = theme::SpringLayer::new(area_id, anim_id, open, pos)
            .pivot(egui::Align2::RIGHT_BOTTOM)
            .width(248.0)
            // 这里不能用裁剪式「拉出来」：按钮比浮层窄得多，裁剪线横在浮层底下
            // 会把它两条底边切成直边，没人挡着，看着像卡片被削掉一截。
            // 改缩放 + 淡入，四角完整，只是从按钮那个角长出来。
            .drift(5.0);
        let shown = theme::spring_layer(&ctx, layer, |ui| {
                egui::Frame::NONE
                    .fill(theme::card_fill())
                    .stroke(egui::Stroke::new(1.0, theme::BORDER))
                    .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
                    .inner_margin(egui::Margin::symmetric(8, 8))
                    .shadow(egui::epaint::Shadow {
                        offset: [0, 2],
                        blur: 10,
                        spread: 0,
                        color: egui::Color32::from_black_alpha(14),
                    })
                    .show(ui, |ui| {
                        ui.set_min_width(232.0);
                        ui.spacing_mut().item_spacing.y = 3.0;
                        ui.label(
                            RichText::new(format!("共 {} 个版本", self.versions.len()))
                                .size(11.0)
                                .color(theme::TEXT_WEAK),
                        );
                        ui.add_space(4.0);
                        if self.versions.is_empty() {
                            ui.label(
                                RichText::new("这个目录中暂无版本")
                                    .size(12.0)
                                    .color(theme::TEXT_WEAK),
                            );
                            return;
                        }
                        // 循环里正借着 self.versions，不能顺手改 self 的别的字段，
                        // 先记下点的是第几行，退出闭包再统一处理。
                        // 浮层右侧只有 8px 内边距，条子外展会越出卡片边框；这里保持内展。
                        ui.spacing_mut().scroll.bar_outer_margin = 0.0;
                        egui::ScrollArea::vertical()
                            .id_salt("home-version-menu")
                            .max_height(280.0)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                for (i, v) in self.versions.iter().enumerate() {
                                    let picked = self.selected == Some(i);
                                    // 每行铺满：selectable_label 默认只占文字宽，
                                    // 高亮色块就一小条，得手动把可用宽度全给它。
                                    let resp = ui.add_sized(
                                        [ui.available_width(), 0.0],
                                        egui::Button::selectable(
                                            picked,
                                            RichText::new(v.name.clone()).size(13.0),
                                        ),
                                    );
                                    if resp.clicked() {
                                        clicked = Some(i);
                                    }
                                }
                            });
                    });
            },
        );
        self.version_menu_rect = shown.map(|r| r.response.rect);

        if let Some(i) = clicked {
            if let Some(name) = self.versions.get(i).map(|v| v.name.clone()) {
                aicraft_core::audit::action(format!("首页：切换到版本 {}", name));
            }
            self.select_version(i);
            self.version_menu_open = false;
        }
    }

    /// 某个版本启动时会不会走隔离布局。
    ///
    /// 设置里开着就一律隔离；关掉之后再看它目录里有没有用户数据——
    /// 有的（options.txt / saves / mods …）仍然按隔离启动，否则改个开关
    /// 就会让玩家「看不见自己的世界」。
    fn launch_isolation(&self, name: &str) -> bool {
        if self.settings.isolate_instances {
            return true;
        }
        aicraft_core::detect_mode(&PathBuf::from(&self.game_dir), name)
            == aicraft_core::InstanceMode::Isolated
    }

    /// 版本页：本地列表 + 选中详情 + 校验 / 补全 / 删除。
    fn versions_page(&mut self, ui: &mut egui::Ui, busy: bool) {
        // 页头整张卡片从上往下落；下面列表的逐行进场由 reveal_row 各自管。
        let head = theme::head_elapsed(&mut self.head_drop_at, self.settings.animate_ui, ui.ctx());
        // 标题行和下面那一列版本行是同一页的开头，包进同一套卡片里，
        // 才不会像一行字浮在页面底色上。卡片自带一圈 16px 内边距，
        // 行尾那句「N 个 · M ms」于是和版本行的正文落在同一条左边线上。
        //
        // 落位动画包在卡片这一层，不包在字上：卡和字同一条位移，
        // 读起来才是「一张卡带着上面的字落下来」。
        theme::card_drop(ui, theme::drop_progress(head), |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("版本列表").size(17.0).strong());
                ui.add_space(4.0);
                if theme::refresh_button(ui, !busy)
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    self.rescan();
                }
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!(
                        "{} 个 · {} ms",
                        self.versions.len(),
                        self.last_scan_ms
                    ))
                    .size(11.0)
                    .color(theme::TEXT_WEAK),
                );
            });
        });
        ui.add_space(10.0);

        if self.versions.is_empty() {
            theme::card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("这个游戏目录中未找到版本")
                        .size(13.0)
                        .color(theme::TEXT_WEAK),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new("请在左侧「版本管理 → 下载版本」中安装一个版本，或前往「版本管理 → 目录列表」更换游戏目录。")
                        .size(11.5)
                        .color(theme::TEXT_WEAK),
                );
            });
            return;
        }

        // 每一行末尾带两枚图标键（管理 / 删除），列表顶到窗口最下面为止。
        //
        // 逐行进场的当前时刻；None 表示这一批早就进场完了，逐行走普通画法。
        let reveal = theme::row_reveal_elapsed(
            &mut self.rows_reveal_at,
            self.settings.animate_ui,
            ui.ctx(),
            theme::ROW_REVEAL_DELAY,
        );
        let mut clicked: Option<usize> = None;
        let mut managing: Option<usize> = None;
        let mut deleting: Option<usize> = None;
        let page_rect = ui.available_rect_before_wrap();
        theme::scroll_outside(ui);
        let list_out = egui::ScrollArea::vertical()
            .id_salt("versions-page-list")
            .auto_shrink([false, false])
            .max_height(page_rect.height())
            .show(ui, |ui| {
                // 每行本身就是一张卡片，行间留一条缝，卡片才分得开。
                ui.spacing_mut().item_spacing.y = 6.0;
                for (i, v) in self.versions.iter().enumerate() {
                    // 纯原版也标一枚：列表里空着会让人以为「没读到」；
                    // 而且这一枚正好把「魔改过的」和「没魔改的」分开。
                    let selected = self.selected == Some(i);
                    let (row, manage, delete) = theme::reveal_row(ui, i, reveal, |ui| {
                        let row = theme::version_item(
                            ui,
                            &v.name,
                            v.loader,
                            selected,
                            theme::ROW_ICONS_RESERVE,
                        );
                        // 两枚图标键贴着行右端排：垃圾桶在最外，齿轮在它左边。
                        // 注册在这一行之后 —— 距离相等时 egui 取最后登记的那个，
                        // 指针压在图标上点到的才是图标，不是整行。
                        let side = theme::ROW_ICON_SIDE;
                        let center_y = row.rect.center().y;
                        let delete_rect = egui::Rect::from_center_size(
                            egui::Pos2::new(row.rect.right() - 14.0 - side * 0.5, center_y),
                            egui::Vec2::splat(side),
                        );
                        let manage_rect = egui::Rect::from_center_size(
                            egui::Pos2::new(
                                delete_rect.left() - theme::ROW_ICON_GAP - side * 0.5,
                                center_y,
                            ),
                            egui::Vec2::splat(side),
                        );
                        let manage = theme::row_icon_button(
                            ui,
                            manage_rect,
                            ("manage-version", i),
                            theme::NavGlyph::Settings,
                            !busy,
                            false,
                        );
                        let delete = theme::row_icon_button(
                            ui,
                            delete_rect,
                            ("delete-version", i),
                            theme::NavGlyph::Trash,
                            !busy,
                            true,
                        );
                        (row.clicked(), manage.clicked(), delete.clicked())
                    });
                    if row {
                        clicked = Some(i);
                    }
                    if manage {
                        managing = Some(i);
                    }
                    if delete {
                        deleting = Some(i);
                    }
                }
            });
        theme::fade_scrolled(ui, &list_out);
        if let Some(i) = clicked {
            if let Some(name) = self.versions.get(i).map(|v| v.name.clone()) {
                aicraft_core::audit::detail(format!("版本列表：选中 {}", name));
            }
            self.select_version(i);
            self.pending_remove = None;
        }
        // 行尾那两枚图标：先走图标，再回头处理整行 —— 同一帧里只会有一个人按下，
        // 但顺序仍按「离指针最近的那个」来，读起来才是对的。
        if let Some(i) = deleting
            && let Some(name) = self.versions.get(i).map(|v| v.name.clone())
        {
            aicraft_core::audit::action(format!("版本列表：删除 {}（等确认）", name));
            // 删除要对着某个具体版本确认，先把选中项挪过去：
            // 确认框里那句「隔离实例会连存档一起删」是按选中项算的。
            self.select_version(i);
            self.pending_remove = Some(name);
        }
        if let Some(i) = managing
            && let Some(name) = self.versions.get(i).map(|v| v.name.clone())
        {
            aicraft_core::audit::action(format!("版本列表：打开 {} 的管理页", name));
            self.select_version(i);
            self.open_manage(&name);
        }
    }

    /// 进「服务端管理」：第一次进要扫一遍磁盘，还要给「新游戏版本」下拉备一份清单。
    fn open_servers(&mut self) {
        self.page = Page::Servers;
        if !self.servers.loaded {
            self.servers
                    .set_extra(&self.settings.server_dirs, &self.settings.hidden_server_dirs);
        }
        if self.server_versions.is_empty() && !self.server_versions_loading {
            self.server_versions_loading = true;
            let mirror = self.settings.mirror;
            std::thread::spawn(move || {
                // 服务端只吃正式版，快照装了也跑不起来；顺手把快照滤掉。
                let result = aicraft_core::transport::fetch_text(
                    &mirror.rewrite(aicraft_core::install::VERSION_MANIFEST_URL),
                )
                .map_err(|e| e.to_string())
                .and_then(|text| aicraft_core::install::parse_manifest(&text));
                let ids = match result {
                    Ok(manifest) => manifest
                        .versions
                        .into_iter()
                        .filter(|version| version.version_type == "release")
                        .map(|version| version.id)
                        .collect(),
                    Err(e) => {
                        logging::warn(format!("取服务端可用的游戏版本失败: {}", e));
                        Vec::new()
                    }
                };
                SERVER_VERSIONS.lock().map(|mut slot| *slot = Some(ids)).ok();
            });
        }
        if let Ok(slot) = SERVER_VERSIONS.lock()
            && let Some(ids) = slot.as_ref() {
            self.server_versions = ids.clone();
        }
    }

    fn servers_page(&mut self, ui: &mut egui::Ui, busy: bool) {
        if let Ok(slot) = SERVER_VERSIONS.lock() {
            if let Some(ids) = slot.as_ref()
                && self.server_versions.len() != ids.len() {
                self.server_versions = ids.clone();
                self.server_versions_loading = false;
                ui.ctx().request_repaint();
            }
        } else {
            ui.ctx().request_repaint_after(Duration::from_millis(120));
        }
        if self.server_versions_loading && self.server_versions.is_empty() {
            ui.ctx().request_repaint_after(Duration::from_millis(120));
        }

        // 正在装的时候每帧都重绘，进度才会动。
        if self.server_rx.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(120));
        }

        let action = serverui::page(
            ui,
            &mut self.servers,
            &self.server_versions,
            busy || self.server_rx.is_some(),
        );
        if let Some(action) = action {
            self.handle_server(action);
        }
    }

    fn handle_server(&mut self, action: serverui::Action) {
        use serverui::Action;
        match action {
            Action::Reload => {
                aicraft_core::audit::action("服务端：重新扫描");
                self.servers.reload();
            }
            Action::PickFolder => {
                aicraft_core::audit::action("服务端：添加服务端目录");
                self.pick_server_folder();
            }
            Action::OpenManage(dir) => {
                aicraft_core::audit::action(format!("服务端：打开 {} 的管理页", dir.display()));
                self.servers.open_manage(&dir);
            }
            Action::CloseManage => {
                self.servers.managing = None;
            }
            Action::InstallCore(dir) => {
                self.install_server_into(dir);
            }
            Action::AskHide(_) => {
                // `list_view` 自己消费掉了，走不到这里。
            }
            Action::Hide(dir) => {
                aicraft_core::audit::action(format!("服务端：从列表移除 {}", dir.display()));
                let key = dir.to_string_lossy().to_lowercase();
                // 两件事同时做：外部目录从「加进来的名单」里拿掉，
                // 所有目录（含 servers/ 下我们自己装的）都记进隐藏名单。
                // 只做前者的话，servers/ 下的那一份下次扫描又冒出来。
                self.settings
                    .server_dirs
                    .retain(|dir| dir.to_lowercase() != key);
                if !self
                    .settings
                    .hidden_server_dirs
                    .iter()
                    .any(|dir| dir.to_lowercase() == key)
                {
                    self.settings.hidden_server_dirs.push(dir.display().to_string());
                }
                self.persist_settings_quietly();
                let (dirs, hidden) = (
                    self.settings.server_dirs.clone(),
                    self.settings.hidden_server_dirs.clone(),
                );
                self.servers.set_extra(&dirs, &hidden);
                if self
                    .servers
                    .managing
                    .as_ref()
                    .is_some_and(|m| m.dir == dir)
                {
                    self.servers.managing = None;
                }
                self.servers.notice = Some(("已从列表中移除，磁盘上的文件未作改动。".to_string(), false));
            }
            Action::LoadLoaders { core, mc_version } => {
                aicraft_core::audit::action(format!(
                    "服务端：查 {} {} 的核心版本",
                    core.label(),
                    mc_version
                ));
                let (tx, rx) = mpsc::channel();
                self.server_rx = Some(rx);
                let mirror = match core {
                    CoreKind::Fabric => self.settings.fabric_mirror,
                    CoreKind::Forge => self.settings.forge_mirror,
                    CoreKind::NeoForge => self.settings.neoforge_mirror,
                    // 代理端不装，走不到这里；给个默认值把 match 补全。
                    CoreKind::Vanilla | CoreKind::Velocity => self.settings.mirror,
                };
                std::thread::spawn(move || {
                    let result = match core {
                        CoreKind::Vanilla | CoreKind::Velocity => Ok(Vec::new()),
                        core => aicraft_core::loader::list_versions(
                            core.loader_kind(),
                            &mc_version,
                            mirror,
                        )
                        .map(|list| list.into_iter().map(|v| v.version).collect()),
                    };
                    let message = match result {
                        Ok(list) => ServerMsg::Loaders {
                            core,
                            mc_version,
                            list,
                        },
                        Err(e) => ServerMsg::LoaderFailed(e),
                    };
                    let _ = tx.send(message);
                });
            }
            Action::Create(request) => {
                let mut plan = request.plan;
                let target = request.target;
                let existing = request.existing;
                plan.mcdr = request.mcdr;
                plan.python = request.python.clone();
                plan.mirror = self.settings.mirror;
                plan.limit_kbps = self.settings.download_limit_kbps;
                plan.memory_mb = plan.memory_mb.max(512);
                let where_to = match &target {
                    Some(dir) => dir.display().to_string(),
                    None => format!("servers/{}", plan.name),
                };
                aicraft_core::audit::action(format!(
                    "服务端：{} {}（{} {}）",
                    if existing { "装核心进" } else { "新建" },
                    where_to,
                    plan.core.label(),
                    plan.mc_version
                ));
                let name = plan.name.clone();
                self.servers.installing = Some(name);
                self.servers.progress = Some(serverui::StepProgress::text("准备中…"));

                let (tx, rx) = mpsc::channel();
                self.server_rx = Some(rx);
                let cancel = aicraft_core::cancel::CancelToken::new();
                let progress_tx = tx.clone();
                std::thread::spawn(move || {
                    let on_progress = move |step: aicraft_core::server::Progress| {
                        use aicraft_core::server::Progress;
                        let message = match step {
                            Progress::Stage(text) => ServerMsg::Stage(text),
                            Progress::Downloading { got, total } => ServerMsg::Bytes { got, total },
                            Progress::Libraries { done, total } => {
                                ServerMsg::Libraries {
                                    done: done as u64,
                                    total: total as u64,
                                }
                            }
                        };
                        let _ = progress_tx.send(message);
                    };
                    let log = |line: &str| logging::info(line);
                    let result = match (&target, existing) {
                        // 目录里已经有东西：允许非空，失败也不删目录。
                        (Some(dir), true) => aicraft_core::server::reinstall(
                            &plan,
                            dir,
                            &cancel,
                            &on_progress,
                            log,
                        ),
                        (Some(dir), false) => aicraft_core::server::create_at(
                            &plan,
                            dir,
                            &cancel,
                            &on_progress,
                            log,
                        ),
                        (None, _) => {
                            aicraft_core::server::create(&plan, &cancel, &on_progress, log)
                        }
                    };
                    let _ = tx.send(ServerMsg::Created(Box::new(result)));
                });
            }
            Action::OpenFolder(dir) => {
                open_in_explorer(&dir);
            }
            Action::OpenConfig(path) => {
                aicraft_core::audit::action(format!("服务端：打开配置 {}", path.display()));
                open_config_file(&path);
            }
            Action::SetEula { dir, accepted } => {
                aicraft_core::audit::action(format!(
                    "服务端：{} 的 EULA {}",
                    dir.display(),
                    if accepted { "同意" } else { "撤回" }
                ));
                match aicraft_core::server::set_eula(&dir, accepted) {
                    Ok(()) => {
                        self.servers.reload();
                        // 管理页里那一份也要跟着更新，否则按钮还停在旧状态。
                        if let Some(managing) = self.servers.managing.as_mut() {
                            managing.eula = accepted;
                        }
                    }
                    Err(e) => {
                        if let Some(managing) = self.servers.managing.as_mut() {
                            managing.error = Some(e);
                        } else {
                            self.servers.notice = Some((e, true));
                        }
                    }
                }
            }
            Action::SaveConfig { path, label, props } => {
                aicraft_core::audit::action(format!("服务端：保存 {} 的配置", label.display()));
                match props.save(&path) {
                    Ok(()) => serverui::config_saved(&mut self.servers),
                    Err(e) => serverui::config_failed(&mut self.servers, e),
                }
            }
            Action::ProbeEnv => {
                // 探测要起几个子进程（`py -3`、`python -m mcdreforged -V`），
                // 加起来一秒多，不能卡在绘制里。
                let (tx, rx) = mpsc::channel();
                self.server_rx = Some(rx);
                std::thread::spawn(move || {
                    let env = aicraft_core::mcdr::detect();
                    let _ = tx.send(ServerMsg::Env {
                        manage: false,
                        env,
                    });
                });
            }
            Action::CheckMcdrUpdate => {
                let (tx, rx) = mpsc::channel();
                self.server_rx = Some(rx);
                std::thread::spawn(move || {
                    let _ = tx.send(ServerMsg::McdrUpdate {
                        manage: false,
                        result: aicraft_core::mcdr::latest_version(),
                    });
                });
            }
            Action::OpenPythonDownload => {
                open_external_url("https://www.python.org/downloads/");
            }
            Action::ProbeManageEnv => {
                if let Some(managing) = self.servers.managing.as_mut() {
                    managing.probing = true;
                }
                let (tx, rx) = mpsc::channel();
                self.server_rx = Some(rx);
                std::thread::spawn(move || {
                    let env = aicraft_core::mcdr::detect();
                    let _ = tx.send(ServerMsg::Env { manage: true, env });
                });
            }
            Action::CheckManageUpdate => {
                let (tx, rx) = mpsc::channel();
                self.server_rx = Some(rx);
                std::thread::spawn(move || {
                    let _ = tx.send(ServerMsg::McdrUpdate {
                        manage: true,
                        result: aicraft_core::mcdr::latest_version(),
                    });
                });
            }
            Action::AskMcdr(dir) => {
                self.servers.confirm_mcdr = Some(dir);
            }
            Action::AdoptMcdr(dir) => {
                aicraft_core::audit::action(format!(
                    "服务端：给 {} 启用 MCDReforged（不可逆）",
                    dir.display()
                ));
                let python = self
                    .servers
                    .managing
                    .as_ref()
                    .and_then(|m| m.env.as_ref())
                    .and_then(|env| env.python.as_ref())
                    .map(|python| python.path.clone());
                let Some(python) = python else {
                    self.servers.notice = Some(("请先准备好 MCDR 环境".to_string(), true));
                    return;
                };
                let memory = self.settings.memory_mb();
                let name = dir
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.servers.installing = Some(name);
                self.servers.progress = Some(serverui::StepProgress::text("准备中…"));
                let (tx, rx) = mpsc::channel();
                self.server_rx = Some(rx);
                let cancel = aicraft_core::cancel::CancelToken::new();
                let progress_tx = tx.clone();
                std::thread::spawn(move || {
                    let on_progress = move |step: aicraft_core::server::Progress| {
                        use aicraft_core::server::Progress;
                        let message = match step {
                            Progress::Stage(text) => ServerMsg::Stage(text),
                            Progress::Downloading { got, total } => ServerMsg::Bytes { got, total },
                            Progress::Libraries { done, total } => ServerMsg::Libraries {
                                done: done as u64,
                                total: total as u64,
                            },
                        };
                        let _ = progress_tx.send(message);
                    };
                    let log = |line: &str| logging::info(line);
                    let result = aicraft_core::server::adopt_mcdr(
                        &dir,
                        &python,
                        memory,
                        &cancel,
                        &on_progress,
                        log,
                    );
                    let _ = tx.send(ServerMsg::Created(Box::new(result)));
                });
            }
            Action::InstallMcdr(dir) => {
                aicraft_core::audit::action(format!(
                    "服务端：在 {} 里建一份带 MCDR 的",
                    dir.display()
                ));
                // 和第 3 步自己勾上那个勾选框等价，只是提前打好了。
                // 管理页刚探过的环境一并带过去：再让玩家探第二次没道理。
                let env = self
                    .servers
                    .managing
                    .as_ref()
                    .and_then(|m| m.env.clone());
                self.install_server_into(dir);
                self.servers.form.mcdr = true;
                self.servers.form.env = env;
            }
        }
    }

    /// 收服务端那条通道的消息。
    fn poll_server(&mut self) {
        let Some(rx) = self.server_rx.take() else {
            return;
        };
        let mut keep = true;
        loop {
            match rx.try_recv() {
                Ok(ServerMsg::Loaders {
                    core,
                    mc_version,
                    list,
                }) => self.servers.set_loader_versions(core, mc_version, list),
                Ok(ServerMsg::LoaderFailed(message)) => {
                    self.servers.fail_loader_versions(message);
                    keep = false;
                }
                Ok(ServerMsg::Stage(text)) => {
                    // 换阶段就重开一份进度：上个阶段的速度不该留到这个阶段，
                    // 而且「查清单 / 读版本描述」这两句会连着来。
                    match self.servers.progress.as_mut() {
                        Some(step) => step.restart(text),
                        None => {
                            self.servers.progress = Some(serverui::StepProgress::text(text));
                        }
                    }
                }
                Ok(ServerMsg::Bytes { got, total }) => {
                    if let Some(step) = self.servers.progress.as_mut() {
                        step.absorb(got, total);
                    }
                }
                Ok(ServerMsg::Libraries { done, total }) => {
                    if let Some(step) = self.servers.progress.as_mut() {
                        // 预置库这一步是文件计数，不是字节数：速度对它没意义。
                        step.text = "预置依赖库".to_string();
                        step.ratio = (total > 0).then(|| (done as f32 / total as f32).min(1.0));
                        step.detail = Some(format!("{} / {} 个", done, total));
                        step.speed_bps = 0.0;
                    }
                }
                Ok(ServerMsg::Created(result)) => {
                    match *result {
                        Ok(server) => {
                            logging::info(format!("服务端 {} 已安装完成", server.name));
                            // 装进玩家自己挑的目录时，这个目录还不认识我们
                            // （没有 aicraft-server.json 之外任何线索也没关系，
                            // 但列表是按目录找的），得记进设置里才留得住。
                            if !server.managed
                                || !server.dir.starts_with(aicraft_core::server::root())
                            {
                                let path = server.dir.display().to_string();
                                if !self
                                    .settings
                                    .server_dirs
                                    .iter()
                                    .any(|dir| dir.to_lowercase() == path.to_lowercase())
                                {
                                    self.settings.server_dirs.push(path);
                                    self.persist_settings_quietly();
                                }
                                self.servers
                    .set_extra(&self.settings.server_dirs, &self.settings.hidden_server_dirs);
                            }
                            self.servers.created(&server.name);
                        }
                        Err(e) => {
                            logging::error(format!("服务端安装失败: {}", e));
                            self.servers.failed(e);
                        }
                    }
                    keep = false;
                }
                Ok(ServerMsg::Env { manage, env }) => {
                    if manage {
                        if let Some(managing) = self.servers.managing.as_mut() {
                            managing.probing = false;
                            managing.env = Some(env);
                        }
                    } else {
                        self.servers.form.probing = false;
                        self.servers.form.env = Some(env);
                    }
                    keep = false;
                }
                Ok(ServerMsg::McdrUpdate { manage, result }) => {
                    match result {
                        Ok(latest) => {
                            let current = if manage {
                                self.servers
                                    .managing
                                    .as_ref()
                                    .and_then(|m| m.env.as_ref())
                                    .and_then(|env| env.mcdr_version.clone())
                            } else {
                                self.servers
                                    .form
                                    .env
                                    .as_ref()
                                    .and_then(|env| env.mcdr_version.clone())
                            }
                            .unwrap_or_default();
                            let text = if current == latest {
                                format!("MCDReforged {} 已是最新版本", latest)
                            } else {
                                format!("最新版本为 {}（当前为 {}）", latest, current)
                            };
                            logging::info(&text);
                            self.servers.notice = Some((text, false));
                        }
                        Err(e) => {
                            logging::warn(&e);
                            self.servers.notice = Some((e, true));
                        }
                    }
                    keep = false;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if self.servers.installing.is_some() {
                        self.servers.failed("安装线程意外终止".to_string());
                    }
                    keep = false;
                    break;
                }
            }
        }
        if keep {
            self.server_rx = Some(rx);
        }
    }


    /// 这一帧换页过渡的进度（0 到 1）。None = 不播（动画关着、或已经播完）。
    ///
    /// 换页的判断放在这里而不是各个入口：只要 `self.page` 和上一帧画出来的
    /// 不是同一页，就重新起一次。入口有七八个，逐个加一句太容易漏。
    fn page_fade(&mut self, ctx: &egui::Context) -> Option<f32> {
        if !self.settings.animate_ui {
            // 关掉时把状态清干净：再打开时才会从零开始，而不是接着旧进度。
            self.fade_mark = self.page;
            self.fade_start = None;
            return None;
        }

        if self.fade_mark != self.page {
            self.fade_mark = self.page;
            self.fade_whole = false;
            // 换到一页就等于换了一批内容：淡入、页头落位与列表的逐行进场
            // 一起重播。下载版本页的清单也在这个函数里 —— 它自己那份时间戳
            // 平时停在 None（上一批早播完了），不重设的话换页回来会直接跳出来。
            restart_entrance(
                &mut self.fade_start,
                &mut self.head_drop_at,
                &mut self.rows_reveal_at,
                &mut self.dirs_reveal_at,
                &mut self.settings_reveal_at,
                &mut self.personalize_reveal_at,
                &mut self.version_mgr.reveal_at,
            );
        }

        // `Clock` 是 Copy 的：先取出来推进一格再放回去，省得为一个字段
        // 借住整个 `self`。
        let mut start = self.fade_start?;
        let elapsed = start.tick(ctx);
        self.fade_start = Some(start);
        if elapsed >= PAGE_FADE_SECS {
            self.fade_start = None;
            self.fade_whole = false;
            return None;
        }

        // 过渡途中 egui 默认会睡过去，得自己把下一帧叫醒。
        ctx.request_repaint();
        Some((elapsed / PAGE_FADE_SECS).clamp(0.0, 1.0))
    }

    /// 侧栏换层（一级 ⇄ 二级目录）这一帧的进度：0 停在一级，1 停在二级。
    ///
    /// 和换页一样，判断只写一处：进二级目录有「版本管理 / 资源下载 /
    /// 拓展功能」三个入口，退回一级还有二级目录里那一行返回，
    /// 逐个在旁边记一次总会漏掉一个。交给 egui 自己补间，
    /// 中途改主意（点进去又马上退回来）也能从当前值接着走，不会跳。
    fn nav_switch(&self, ctx: &egui::Context) -> f32 {

        let target = self.page.nav_group() != 0;
        if !self.settings.animate_ui {
            // 动画关着就直接落位，不记中间值，省得下次打开时从半路接着走。
            return if target { 1.0 } else { 0.0 };
        }
        let id = egui::Id::unique(egui::IdSalt::new("nav-switch"));
        ctx.animate_bool_with_time(id, target, NAV_SWITCH_SECS)
    }

    /// 正文：按当前页画各自的内容。
    ///
    /// 单拆一个函数是因为换页过渡要把它整个包起来（先画完、再整体变换），
    /// 顺手也让 `ui` 里那个 match 只留一处。
    fn page_body(&mut self, ui: &mut egui::Ui, busy: bool) {
        match self.page {
            Page::Home => self.home_page(ui, busy),
            Page::Dirs => self.dirs_page(ui, busy),
            Page::Versions => self.versions_page(ui, busy),
            Page::Download => self.download_page(ui, busy),
            Page::Resources => self.resources_page(ui, busy),
            Page::Settings => self.settings_page(ui, busy),
            Page::Personalize => self.personalize_page(ui, busy),
            Page::Servers => self.servers_page(ui, busy),
        }
    }

    /// 「个性化」页：目前只有动画一条。
    fn personalize_page(&mut self, ui: &mut egui::Ui, _busy: bool) {
        let before = self.settings.clone();

        // 和设置页同一套：页头先落位，三节再按队列浮上来。
        let head = theme::head_elapsed(&mut self.head_drop_at, self.settings.animate_ui, ui.ctx());
        theme::title_drop(ui, theme::drop_progress(head), |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("个性化").size(17.0).strong());
            });
        });
        ui.add_space(8.0);

        // 和设置页同一套宽度算法：右让 24px，滚动条才不压着卡片边。
        let card_width = (ui.available_width() - 32.0 - 24.0).max(320.0);
        let reveal = theme::row_reveal_elapsed(
            &mut self.personalize_reveal_at,
            self.settings.animate_ui,
            ui.ctx(),
            theme::ROW_REVEAL_DELAY,
        );

        egui::ScrollArea::vertical()
            .id_salt("personalize-page")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                settings::section_card(ui, 0, reveal, "界面动画", |ui| {
                    ui.set_width(card_width);
                    if theme::switch(ui, "界面切换时播放过渡动画", self.settings.animate_ui, true)
                        .clicked()
                    {
                        self.settings.animate_ui = !self.settings.animate_ui;
                        // 关掉之后控件也得立刻停手：所有动画件都读这个全局量。
                        theme::set_animations(self.settings.animate_ui);
                        // 刚打开就当场播一次，不用再换一页才知道效果。
                        self.fade_start = if self.settings.animate_ui {
                            Some(theme::Clock::new())
                        } else {
                            None
                        };
                    }
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "关闭后页面与侧边栏的切换立即完成，不再有过渡过程。仅影响界面，不影响游戏。",
                        )
                        .size(10.5)
                        .color(theme::TEXT_WEAK),
                    );
                });

                ui.add_space(6.0);
                settings::section_card(ui, 1, reveal, "背景图与透明度", |ui| {
                    ui.set_width(card_width);
                    self.wallpaper_card(ui);
                    settings::divider(ui);
                    self.alphas_card(ui);
                    settings::divider(ui);
                    self.titlebar_card(ui);
                });

                ui.add_space(6.0);
                settings::section_card(ui, 2, reveal, "界面主题色", |ui| {
                    ui.set_width(card_width);
                    // 记下「点的是哪个颜色、点在哪儿」：颜色要换，起点要用它当水花的圆心。
                    let mut picked: Option<(aicraft_core::settings::ThemeColor, egui::Pos2)> = None;
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
                        for color in aicraft_core::settings::ThemeColor::ALL {
                            let swatch =
                                theme::color_swatch(ui, color, color == self.settings.theme_color);
                            // 先把圆心取出来：`on_hover_text` 会把 Response 整个吃掉。
                            let center = swatch.rect.center();
                            if swatch.on_hover_text(color.label()).clicked() {
                                picked = Some((color, center));
                            }
                        }
                    });
                    if let Some((color, origin)) = picked {
                        self.settings.theme_color = color;
                        // 强调色进了全局样式，改完得立刻重装一次，
                        // 否则要等下次启动才看得见新颜色。有动画时这一下交给涟漪：
                        // 它先抓一张旧画面，装上新色，再从点下去的地方把旧画面揭开。
                        self.ripple.begin(ui.ctx(), origin, color);
                    }
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!(
                            "当前：{}。取自游戏中的十六种染料色，用于按钮、选中项与强调文字的颜色。",
                            self.settings.theme_color.label()
                        ))
                        .size(10.5)
                        .color(theme::TEXT_WEAK),
                    );
                });
            });

        if self.settings != before {
            aicraft_core::audit::log_settings_changes(&before, &self.settings);
            self.persist_settings_quietly();
        }
    }

    /// 个性化页里的「透明标题栏」开关。
    ///
    /// 默认不勾：顶栏是窗口的门面（标题、账号、最小化、关闭），压成实心
    /// 主题色时那几样东西在哪一眼就找得到，整扇窗也有个主题色的框。
    /// 想要壁纸一直铺到顶的玩家再自己勾上，勾了也只在有背景图时生效。
    fn titlebar_card(&mut self, ui: &mut egui::Ui) {
        let on = self.settings.transparent_titlebar;
        if theme::switch(ui, "顶部标题栏透明", on, true).clicked() {
            self.settings.transparent_titlebar = !on;
            // 顶栏就在头顶上，勾完立刻看得到效果。有动画时这一下交给擦除：
            // 它先趁顶栏还是旧样子拍一张，再把新样子灌进主题。
            self.wipe.begin(ui.ctx(), self.settings.transparent_titlebar);
        }
    }

    /// 个性化页里的「背景图」那张卡。
    ///
    /// 图本身存在数据目录里（见 `settings::background_path`），设置里只留
    /// 一个原文件名：够在界面上说「现在用的是哪张」，也不会因为玩家把
    /// 原图挪走就整块失效。
    fn wallpaper_card(&mut self, ui: &mut egui::Ui) {
        let using_default = self.settings.background_image.trim()
            == aicraft_core::settings::DEFAULT_BACKGROUND_NAME;
        ui.horizontal(|ui| {
            if theme::dialog_button(ui, "选择图片", true, 96.0).clicked() {
                self.pick_wallpaper();
            }
            ui.add_space(8.0);
            // 换成自己的图之后，出厂那张要留一条路回去——不然只能重装。
            if theme::dialog_button(ui, "恢复默认", !using_default, 96.0).clicked() {
                self.restore_default_wallpaper();
            }
            ui.add_space(8.0);
            let has = !self.settings.background_image.trim().is_empty();
            if theme::dialog_button(ui, "移除背景", has, 96.0).clicked() {
                self.clear_wallpaper();
            }
            ui.add_space(10.0);
            let name = self.settings.background_image.trim();
            if name.is_empty() {
                ui.label(
                    RichText::new("未设置背景图，界面使用不透明的浅色底。")
                        .size(10.5)
                        .color(theme::TEXT_WEAK),
                );
            } else if using_default {
                ui.label(
                    RichText::new("出厂壁纸")
                        .size(10.5)
                        .color(theme::TEXT_WEAK),
                );
            } else {
                ui.label(
                    RichText::new(name)
                        .size(10.5)
                        .color(theme::TEXT_WEAK),
                );
            }
        });

        ui.add_space(8.0);
        if let Some(note) = self.wallpaper_note.clone() {
            ui.add_space(4.0);
            ui.label(RichText::new(note).size(10.5).color(theme::DANGER));
        }
    }

    /// 背景卡下半截：三块底色各一根滑杆——顶栏与侧栏、中央区、卡片。
    ///
    /// 顶栏和侧栏合成一根：它们是同一圈贴着窗口边的白栏，分开调只会调出一
    /// 道不齐的边。值只在摆了背景图时看得见效果——没有图可透，各块一律是
    /// 不透明原色。
    fn alphas_card(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        changed |= Self::alpha_row(ui, "顶栏与侧边栏", &mut self.settings.ui_alphas.chrome);
        ui.add_space(2.0);
        changed |= Self::alpha_row(ui, "右侧背景", &mut self.settings.ui_alphas.background);
        ui.add_space(2.0);
        changed |= Self::alpha_row(ui, "每一张卡片", &mut self.settings.ui_alphas.card);
        if changed {
            // 当场灌进主题：底图看得见，拖的时候整块界面跟着变。
            theme::set_alphas(self.settings.ui_alphas);
        }

    }

    /// 透明度的每一行：名字 + 滑杆 + 百分比。
    ///
    /// 滑杆内部是 0..=1，这里一路映射到 0..=255：最左全透、最右全不透。
    /// 百分比按 255 折算，和设置里存的原始值对得上。
    fn alpha_row(ui: &mut egui::Ui, label: &str, value: &mut u8) -> bool {
        let mut ratio = (*value as f32 / 255.0).clamp(0.0, 1.0);
        let changed = theme::slider_row(ui, label, &mut ratio, |ratio| {
            format!("{}%", (ratio * 255.0).round() as u32 * 100 / 255)
        });
        if changed {
            *value = (ratio * 255.0).round().clamp(0.0, 255.0) as u8;
        }
        changed
    }

    fn settings_page(&mut self, ui: &mut egui::Ui, busy: bool) {
        let before = self.settings.clone();

        // 页头先从上往下落，各小节等它落位之后再依次浮上来 —— 和版本管理、
        // 资源下载是同一条时间轴（同一个 0.20 秒落位、同一个 0.30 秒进场、
        // 同一个 0.04 秒错峰）。少了这一层，这两页只有整块淡入，一眼就看得出
        // 和别的页面不是一个风格。
        let head = theme::head_elapsed(&mut self.head_drop_at, self.settings.animate_ui, ui.ctx());
        theme::title_drop(ui, theme::drop_progress(head), |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("设置").size(17.0).strong());
                ui.add_space(4.0);
                // 和「下载版本」页的刷新键长得一样、位置也一样：标题右边那个小图标。
                // 恢复默认会丢掉一整套偏好，所以点它不是立刻生效，而是先问一句。
                if theme::reset_button(ui, !busy)
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    self.reset_confirm = true;
                }
            });
        });
        ui.add_space(8.0);

        let reveal = theme::row_reveal_elapsed(
            &mut self.settings_reveal_at,
            self.settings.animate_ui,
            ui.ctx(),
            theme::ROW_REVEAL_DELAY,
        );
        let action = {
            // 按「显示」那一档筛过再交给设置页：`entries` 的 `min` 是
            // 「至少这么严重」，选「错误」就只剩错误行，选「详细」才是全部。
            let entries = logging::entries(Some(self.log_view));
            egui::ScrollArea::vertical()
                .id_salt("settings-page")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    settings::page(
                        ui,
                        &mut self.settings,
                        &mut self.log_view,
                        &entries,
                        &mut self.java_scan,
                        busy,
                        reveal,
                    )
                })
                .inner
        };

        if let Some(action) = action {
            aicraft_core::audit::action(action.describe());
            match action {
                settings::Action::ExportLog => self.export_log(),
                settings::Action::ClearLog => {
                    logging::clear();
                    logging::info("日志已清空");
                }
                settings::Action::AddJava => self.pick_java(),
            }
        }

        if self.settings != before {
            // 设置控件直接改字段（见 `settings::page` 的注释），没有统一的
            // “提交”时刻，所以每帧比一次快照，把「哪一项从什么变成了什么」记下来。
            aicraft_core::audit::log_settings_changes(&before, &self.settings);
            self.persist_settings_quietly();
        }
    }

    /// 选中下标越界时当作没选（删除版本之后索引会变）。
    fn selected_timeout(&self) -> Option<usize> {
        self.selected.filter(|i| *i < self.versions.len())
    }

    /// 目录列表页：官方目录、当前目录、自己加过的目录，以及添加/切换/移除。
    fn dirs_page(&mut self, ui: &mut egui::Ui, busy: bool) {
        let current = self.game_dir.clone();
        let extra = self.settings.game_dirs.clone();
        let show_official = !self.settings.hide_official_dir;
        let head = theme::head_elapsed(&mut self.head_drop_at, self.settings.animate_ui, ui.ctx());
        // 各行等标题落位之后再依次浮上来，和版本列表、下载版本用的是同一套节奏。
        let elapsed = theme::row_reveal_elapsed(
            &mut self.dirs_reveal_at,
            self.settings.animate_ui,
            ui.ctx(),
            theme::ROW_REVEAL_DELAY,
        );
        let action = dirs::page(
            ui,
            &current,
            &extra,
            show_official,
            busy,
            theme::drop_progress(head),
            elapsed,
        );

        if let Some(action) = &action {
            aicraft_core::audit::action(action.describe());
        }
        match action {
            Some(dirs::Action::Switch(path)) => self.set_game_dir(path),
            Some(dirs::Action::Add) => self.pick_game_dir(),
            Some(dirs::Action::Remove(path)) => {
                self.settings
                    .game_dirs
                    .retain(|d| !d.eq_ignore_ascii_case(&path));
                self.persist_settings_quietly();
                self.rows_changed();
                logging::info(format!("已从目录列表移除 {}", path));
            }
            Some(dirs::Action::HideOfficial) => {
                self.settings.hide_official_dir = true;
                self.persist_settings_quietly();
                self.rows_changed();
                logging::info("已将官方目录从列表中移除（磁盘内容未变动）");
            }
            Some(dirs::Action::ShowOfficial) => {
                self.settings.hide_official_dir = false;
                self.persist_settings_quietly();
                self.rows_changed();
                logging::info("已把官方目录重新显示在列表里");
            }
            Some(dirs::Action::Rescan) => self.rescan(),
            None => {}
        }
    }

    /// 换到某个游戏目录：改 App 字段、存进设置、重新扫描。
    fn set_game_dir(&mut self, path: String) {
        if path == self.game_dir {
            return;
        }
        logging::info(format!("游戏目录切换为 {}", path));
        self.game_dir = path;
        // 换了游戏目录，官方启动器自带的那份 Java 也跟着换了地方：
        // 重新喂一次目录，下次扫描才找得到它。
        self.java_scan
            .set_game_dir(std::path::Path::new(&self.game_dir));
        self.java_scan.restart();
        self.settings.game_dir = self.game_dir.clone();
        self.persist_settings_quietly();
        self.rescan();
    }

    /// 「下载版本」页：和「版本列表」平级画在正文里。
    fn download_page(&mut self, ui: &mut egui::Ui, busy: bool) {
        // 第一次进这一页（包括用 AICRAFT_PAGE=download 直接落进来）就顺手拉清单
        if !self.version_mgr.open {
            self.version_mgr.open = true;
            if self.version_mgr.needs_fetch() && self.busy.is_none() {
                self.start_fetch_manifest();
            }
        }
        let busy_hint = self.busy.clone();
        let busy_arg = if busy { busy_hint.as_deref() } else { None };

        // 标题和筛选永远都在：哪怕是选加载器那一步，玩家也该看得见
        // 自己挑的是哪个版本、还能换个关键词找别的。
        let head = theme::head_elapsed(&mut self.head_drop_at, self.settings.animate_ui, ui.ctx());
        let mut action = versions::header(ui, &mut self.version_mgr, busy_arg, head);

        // 第二步（选加载器）整块顶掉版本清单。不是接在清单底下——那样两边
        // 都挤，玩家还得把清单滚开才看得全卡片。清单这会儿也用不上：
        // 版本在第一步就挑定了。
        if self.wizard.as_ref().is_some_and(wizard::wants_inline) {
            self.wizard_card(ui, busy);
        } else if let Some(from_list) = versions::list(
            ui,
            &mut self.version_mgr,
            busy_arg,
            self.settings.animate_ui,
        ) {
            action = action.or(Some(from_list));
        }

        if let Some(action) = &action {
            aicraft_core::audit::action(action.describe());
        }
        match action {
            Some(Action::Refresh) => self.start_fetch_manifest(),
            Some(Action::Install(official_id)) => self.open_wizard(official_id),
            Some(Action::ImportPack) => self.pick_pack(),
            None => {}
        }
    }

    /// 让玩家挑一个整合包文件。
    ///
    /// 对话框会阻塞主线程几十毫秒（PowerShell 起进程），和「导出日志」那边
    /// 是同一套做法——不值得为它再引入一个异步通道。
    fn pick_pack(&mut self) {
        if self.busy.is_some() {
            return;
        }
        let start = PathBuf::from(&self.game_dir);
        match pick_pack_blocking(&start) {
            Ok(Some(path)) => self.take_pack_file(path),
            Ok(None) => {}
            Err(e) => {
                logging::warn(format!("打开整合包选择框失败：{}", e));
                self.pack.fail(start, e);
            }
        }
    }

    /// 换皮肤：先让玩家挑一张 PNG，挑到了就交给衣柜上传。
    ///
    /// 对话框和别的选择框一样直接阻塞主线程几十毫秒 —— 为它再起一个线程
    /// 加一条通道，代码量翻倍而玩家感觉不出区别。
    fn pick_skin_for(&mut self, account: &StoredAccount) {
        if !aicraft_core::skinservice::supports(account.api_root.as_deref()) {
            return;
        }
        let start = PathBuf::from(&self.game_dir);
        let start = if start.is_dir() {
            start
        } else {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
        };
        match pick_skin_blocking(&start) {
            Ok(Some(path)) => match std::fs::read(&path) {
                Ok(bytes) => {
                    aicraft_core::audit::action(format!("账户：给 {} 上传皮肤", account.name));
                    self.wardrobe.upload(account, bytes);
                }
                Err(e) => {
                    logging::warn(format!("读皮肤图失败：{}", e));
                    self.wardrobe
                        .room(&account.uuid)
                        .note = Some((format!("无法读取这张图片：{}", e), true));
                }
            },
            Ok(None) => {}
            Err(e) => {
                logging::warn(format!("打开皮肤选择框失败：{}", e));
                self.wardrobe
                    .room(&account.uuid)
                    .note = Some((format!("无法打开选择框：{}", e), true));
            }
        }
    }

    /// 给皮肤库里正在编辑的那一条换一张贴图。
    ///
    /// 挑完只放进草稿，不落盘：玩家还得点「保存」才算数，中途反悔就点取消。
    fn pick_edit_image(&mut self, ctx: &egui::Context) {
        let start = PathBuf::from(&self.game_dir);
        let start = if start.is_dir() {
            start
        } else {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
        };
        match pick_skin_blocking(&start) {
            Ok(Some(path)) => match std::fs::read(&path) {
                Ok(bytes) => {
                    let owner = self
                        .wardrobe
                        .editing()
                        .map(|(uuid, _)| uuid.to_string());
                    if let Err(e) = self.wardrobe.set_edit_png(ctx, bytes) {
                        logging::warn(format!("换模板贴图失败：{}", e));
                        if let Some(uuid) = owner {
                            self.wardrobe.room(&uuid).note = Some((e, true));
                        }
                    }
                }
                Err(e) => {
                    logging::warn(format!("读皮肤图失败：{}", e));
                }
            },
            Ok(None) => {}
            Err(e) => {
                logging::warn(format!("打开皮肤选择框失败：{}", e));
            }
        }
    }

    /// 处理离线皮肤面板这一帧的结果。`inline` 为真时是「已保存账户」页离线卡片
    /// 展开区里内嵌的面板，否则是「离线账户」页的独立面板；两处各用一个
    /// `Panel` 实例，草稿互不串台。保存成功都清掉该 UUID 的头像缓存，让卡片头
    /// 与账号列表下一帧按新贴图重画。
    fn apply_offline_skin_outcome(
        &mut self,
        outcome: Option<offline_skin_ui::Outcome>,
        ctx: &egui::Context,
        inline: bool,
    ) {
        match outcome {
            Some(offline_skin_ui::Outcome::PickImage) => self.pick_offline_skin(ctx, inline),
            Some(offline_skin_ui::Outcome::Saved(uuid)) => {
                aicraft_core::audit::action("账户：保存离线皮肤");
                logging::info(format!("离线皮肤已保存（{}）", uuid));
                self.skin_tex.remove(&uuid);
                self.skin_tried.remove(&uuid);
            }
            None => {}
        }
    }

    /// 给离线皮肤面板挑一张本地 PNG。挑完只放进草稿，点「保存皮肤」才落盘。
    /// `inline` 决定喂回哪个面板：卡片展开区专用的实例，还是「离线账户」页的实例。
    fn pick_offline_skin(&mut self, _ctx: &egui::Context, inline: bool) {
        let start = PathBuf::from(&self.game_dir);
        let start = if start.is_dir() {
            start
        } else {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
        };
        let panel = if inline {
            &mut self.offline_card_skin
        } else {
            &mut self.offline_skin
        };
        match pick_skin_blocking(&start) {
            Ok(Some(path)) => match std::fs::read(&path) {
                Ok(bytes) => panel.set_custom(&path, bytes),
                Err(e) => {
                    logging::warn(format!("读离线皮肤图失败：{}", e));
                    panel.set_error(format!("无法读取这张图片：{}", e));
                }
            },
            Ok(None) => {}
            Err(e) => {
                logging::warn(format!("打开皮肤选择框失败：{}", e));
                panel.set_error(format!("无法打开选择框：{}", e));
            }
        }
    }

    /// 打开装版本的向导：先起名，再决定装不装加载器。
    fn open_wizard(&mut self, official_id: String) {
        if self.busy.is_some() {
            return;
        }
        aicraft_core::audit::action(format!("下载版本：开始安装 {}", official_id));
        self.wizard = Some(wizard::Wizard::new(&official_id));
    }

    /// 画向导，并把它的动作接上后台任务。
    ///
    /// 只有第一步（起名）走弹窗；第二步（加载器）是嵌在「下载版本」页里的
    /// 一张卡片，由 `download_page` 负责画，这里直接跳过。
    fn show_wizard(&mut self, ctx: &egui::Context, busy: bool) {
        let Some(mut state) = self.wizard.take() else {
            return;
        };
        if wizard::wants_inline(&state) {
            // 第二步交给页面自己画，别在这里把它变回弹窗。
            self.wizard = Some(state);
            return;
        }
        let game_dir = PathBuf::from(&self.game_dir);
        let outcome = wizard::show(ctx, &mut state, &game_dir, busy);
        self.wizard_outcome(state, outcome);
    }

    /// 接住向导吐出来的动作：弹窗和页内卡片走的是同一套。
    fn wizard_outcome(&mut self, mut state: wizard::Wizard, outcome: wizard::Outcome) {
        match outcome {
            wizard::Outcome::Idle => self.wizard = Some(state),
            wizard::Outcome::Cancel => {
                logging::info("取消安装");
            }
            wizard::Outcome::Act(wizard::Action::Load { game_version, kind }) => {
                state.loading = true;
                state.load_error = None;
                self.start_fetch_loader_versions(game_version, kind);
                self.wizard = Some(state);
            }
            wizard::Outcome::Act(wizard::Action::Start {
                official_id,
                instance,
                loader,
            }) => {
                self.start_install(official_id, instance, loader);
            }
        }
    }

    /// 把向导第二步（加载器）的那张卡片画进下载页，并把动作接上。
    fn wizard_card(&mut self, ui: &mut egui::Ui, busy: bool) {
        let Some(mut state) = self.wizard.take() else {
            return;
        };
        if !wizard::wants_inline(&state) {
            self.wizard = Some(state);
            return;
        }
        ui.add_space(12.0);
        // 卡片把清单那一整块接手过来，就跟着撑满剩下的高度——不然它贴着
        // 标题浮在上半页，底下空一大片灰，看着像没画完。
        // 减去 12（上面的空）+ 30（底部呼吸），再扣掉卡片自己 14×2 的内边距。
        let page_h = ui.available_height();
        let outcome = theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_min_height((page_h - 56.0).max(WIZARD_CARD_MIN_H));
            wizard::show_loader_card(ui, &mut state, busy)
        });
        let outcome = outcome.inner;
        self.wizard_outcome(state, outcome);
    }

    /// 启动游戏。正版账号优先；没登录就用离线名字。
    fn start_launch(&mut self) {
        let Some(entry) = self.selected_version().cloned() else {
            return;
        };
        // 父版本（原版）不在盘上就别急着启动：链读不出来，报出来的只会是
        // 一句「系统找不到指定的路径」。先问一句「缺的是 26.3，装吗」。
        if self.blocked_by_missing_parent(&entry.name) {
            return;
        }
        // 没账号也没离线名字：直接开会把空名字塞给游戏，身份是空的。
        // 与其在日志里留一句看不懂的报错，不如把账户窗口递到眼前。
        if self.account.is_none() && self.username.trim().is_empty() {
            logging::warn("尚未配置账户：请设置离线名称或登录正版账户。");
            self.open_account();
            return;
        }
        let game_dir = PathBuf::from(&self.game_dir);
        let own = aicraft_core::instancecfg::load(&game_dir, &entry.name);
        let (window_width, window_height) = window_size_for(&own, &self.settings);
        let fullscreen = is_fullscreen_for(&own, &self.settings);
        if fullscreen {
            logging::info("游戏窗口：全屏");
        } else if let (Some(width), Some(height)) = (window_width, window_height) {
            // 「最大化」是拿屏幕工作区尺寸冒充的窗口大小，量歪了会开出一个
            // 比桌面还大的窗口 —— 记一行，出问题时能对上号。
            logging::info(format!("游戏窗口：{} × {}", width, height));
        }
        let (max_memory_mb, extra_jvm_args, java_path) =
            launch_config_for(&own, &self.settings);
        if !own.follow_global {
            // 日志要能对上「界面上写的是什么、实际传了什么」，所以窗口报的是
            // 算完的尺寸（最大化已经把工作区量进去了），调优报的是开关状态。
            let window = match (fullscreen, window_width, window_height) {
                (true, _, _) => "全屏".to_string(),
                (false, Some(width), Some(height)) => format!("{} × {}", width, height),
                (false, _, _) => "自动".to_string(),
            };
            logging::info(format!(
                "{} 使用独立的游戏设置：内存 {} MiB，窗口 {}，Java {}，JVM 调优{}",
                entry.name,
                max_memory_mb,
                window,
                match &java_path {
                    Some(path) => path.display().to_string(),
                    None => "自动选择".to_string(),
                },
                if tune_jvm_for(&own, &self.settings) {
                    "开启"
                } else {
                    "关闭"
                }
            ));
        }
        // 「仍然用它启动」只对这一个实例、这一次有效，用掉就抹掉。
        let allow_java_mismatch = self
            .java_override
            .take()
            .is_some_and(|name| name == entry.name);
        let opts = LaunchOptions {
            max_memory_mb,
            min_memory_mb: self.settings.min_memory_mb,
            extra_jvm_args,
            java_path,
            java_paths: self
                .settings
                .java_paths
                .iter()
                .map(PathBuf::from)
                .collect(),
            window_width,
            window_height,
            fullscreen,
            // 实例级显卡偏好待定（注册表按 exe 而非实例记录，两份实例会互相覆盖），
            // 这一项继续听全局。
            high_performance_gpu: self.settings.high_performance_gpu,
            allow_java_mismatch,
            tune_jvm: tune_jvm_for(&own, &self.settings),
        };
        let current = self.account.clone();
        let fallback_name = self.username.clone();
        let launcher_mode = self.settings.launcher_mode;
        // 没有 ID 时不拦启动：离线照样能玩，`prepare_launch_account`
        // 看到空 ID 会直接退回离线并说明原因。
        let client_id = auth::DEFAULT_CLIENT_ID;

        // 设置里开着就一律隔离；关掉之后退回按目录内容判断，
        // 这样已经有自己存档的版本不会因为改了个开关就「看不见世界」。
        let detected = aicraft_core::detect_mode(&game_dir, &entry.name);
        let mode = if self.settings.isolate_instances {
            aicraft_core::InstanceMode::Isolated
        } else {
            detected
        };

        if mode == aicraft_core::InstanceMode::Isolated {
            // 把目录结构建出来，让用户立刻能看到它在哪
            let _ = aicraft_core::ensure_instance(&game_dir, &entry.name);
            if detected == aicraft_core::InstanceMode::Shared && game_dir.join("saves").is_dir() {
                // 这个版本以前是共享的。隔离之后它看不到根目录的存档——
                // 东西没被删，只是换了个地方找，得说一声。
                logging::info(format!(
                    "{} 本次按隔离模式启动：原先共享的存档仍位于 {}/saves，如需使用请手动移入 versions/{}/",
                    entry.name,
                    game_dir.display(),
                    entry.name
                ));
            }
        }

        // 弹窗和后台线程共用一个开关：按钮置位，线程在下个步骤之间看见就收手。
        let launch = launchview::Launch::new(&entry.name);
        let token = launch.token.clone();
        self.launch_view = Some(launch);

        self.spawn_task(format!("正在启动 {}", entry.name), move |tx| {
            // 正版会话过期就在后台续一次，别让过期令牌进游戏。
            // 续期要连微软，慢的时候能好几秒——先报一步，别让面板空转。
            report_launch_step(&tx, 1, "检查正版会话…");
            if token.is_cancelled() {
                return Err(CANCELLED.to_string());
            }
            let (account, note, renewed) =
                prepare_launch_account(current.as_ref(), &fallback_name, client_id);
            if let Some(note) = note {
                // 两处都发：日志留档，面板上那句话才是玩家真能看见的。
                let _ = tx.send(TaskMsg::Log(note.clone()));
                let _ = tx.send(TaskMsg::LaunchWarning(note));
            }
            if let Some(account) = renewed {
                let _ = tx.send(TaskMsg::Account(account));
            }
            do_launch(
                &game_dir,
                &entry,
                &account,
                &opts,
                mode,
                launcher_mode,
                &token,
                &tx,
            )
        });
    }

    /// 校验某一份实例的资源。
    ///
    /// 接版本名而不是「当前选中」：这个动作现在从两处来 —— 版本列表行尾的
    /// 齿轮进管理页之后，和首页的齿轮进来一样，选中项未必是眼前这一份。
    fn start_verify(&mut self, instance: &str) {
        let Some(entry) = self
            .versions
            .iter()
            .find(|v| v.name == instance)
            .cloned()
        else {
            return;
        };
        if self.blocked_by_missing_parent(&entry.name) {
            return;
        }
        let game_dir = PathBuf::from(&self.game_dir);

        self.spawn_task(format!("正在校验 {}", entry.name), move |tx| {
            do_verify(&game_dir, &entry, &tx)
        });
    }

    /// 这个版本缺父版本吗？缺就记下来、摆出「要不要现在装上」，并返回 true。
    ///
    /// 直接拿去启动只会得到一句「读取 …26.3.json 失败：系统找不到指定的路径」，
    /// 玩家还以为是自己装坏了。缺什么就说缺什么，顺手给一个按钮。
    fn blocked_by_missing_parent(&mut self, instance: &str) -> bool {
        let game_dir = PathBuf::from(&self.game_dir);
        let Some(parent) = aicraft_core::version::missing_parent(&game_dir, instance) else {
            return false;
        };
        logging::warn(format!(
            "{} 依赖 {}，但 {} 未安装：请先安装父版本后再启动",
            instance, parent, parent
        ));
        self.parent_prompt = Some((instance.to_string(), parent));
        true
    }

    /// 「缺 Java，要不要我下给你」/「这个 Java 版本对不上」。
    ///
    /// 文案刻意不复述版本号之外的东西：玩家此刻只想知道
    /// 「点这个能不能进去玩」，多说反而要他自己判断。
    ///
    /// 两种形态共用一张卡：`path` 为空是本机根本没有这个主版本
    /// （只能装），有值则是设置里指定了一份对不上的（可以先硬用）。
    fn java_prompt_modal(&mut self, ctx: &egui::Context, busy: bool) {
        let Some(prompt) = self.java_prompt.as_ref() else {
            return;
        };
        let major = prompt.major;
        let mismatch = prompt.path.is_some();
        // 「设置里那份是什么」只用来写字，别在这里动它。
        let pinned_text = match prompt.actual {
            Some(actual) => format!("Java {}", actual),
            None => "无法识别版本的 Java".to_string(),
        };
        // 比要求更老的 Java 读不了这个版本的字节码，硬用也起不来 ——
        // 那种情况就别给一个点了必然失败的按钮。
        let hopeless = mismatch && prompt.actual.is_some_and(|actual| actual < major);
        let progress = prompt.progress.clone();
        let error = prompt.error.clone();
        let running = progress.is_some();
        // 自动下载只认得 8/17/21/25。别给一个点了必然失败的按钮，
        // 那种版本只能自己去装，那就把页面递到眼前。
        let can_install = aicraft_core::javadl::SUPPORTED.contains(&major);

        let mut install = false;
        let mut open_page = false;
        let mut use_anyway = false;
        let mut dismissed = false;
        let response = egui::Modal::new(egui::Id::unique("aicraft-java-prompt"))
            .frame(theme::dialog_frame())
            .show(ctx, |ui| {
                ui.set_width(410.0);
                let title = if mismatch {
                    "指定的 Java 版本与此版本要求不符".to_string()
                } else {
                    format!("此版本需要 Java {}", major)
                };
                ui.label(RichText::new(title).size(15.0).strong());
                ui.add_space(6.0);
                let body = if mismatch {
                    // 更老的是真起不来，更高的是「能跑但别处容易翻车」——
                    // 两句话不能说成同一句。
                    if prompt.actual.is_some_and(|actual| actual < major) {
                        format!(
                            "此版本要求 Java {}，设置中指定的是 {}。低于该要求的 Java 无法加载\
                             此版本的字节码，启动将会失败。",
                            major, pinned_text
                        )
                    } else {
                        format!(
                            "此版本要求 Java {}，设置中指定的是 {}。较高的版本通常仍可运行；\
                             但部分模组与运行环境可能因此出现问题。",
                            major, pinned_text
                        )
                    }
                } else if can_install {
                    format!(
                        "本机未找到可用的 Java {}。启动器可下载 Eclipse Temurin JRE 并安装至\
                         数据目录，下次启动时自动使用。",
                        major
                    )
                } else {
                    format!(
                        "本机未找到可用的 Java {}，且启动器不提供该版本的自动安装。",
                        major
                    )
                };
                ui.label(
                    RichText::new(body)
                        .size(11.5)
                        .color(theme::TEXT_WEAK),
                );
                ui.add_space(4.0);
                let foot = if !can_install {
                    format!(
                        "启动器仅支持自动安装 Java {}。Java {} 需自行从 Eclipse Temurin 或 \
                         Oracle 下载安装，完成后在「设置 → 游戏 → Java 路径」中指定。",
                        aicraft_core::javadl::SUPPORTED
                            .iter()
                            .map(|major| major.to_string())
                            .collect::<Vec<_>>()
                            .join(" / "),
                        major
                    )
                } else if mismatch {
                    "安装完成后，指定的 Java 会恢复为「自动选择」，以免再次遇到同样的问题。"
                        .to_string()
                } else {
                    "下载大小约 40 MB，优先使用清华大学镜像；镜像不可用时回退至官方源，速度较慢。"
                        .to_string()
                };
                ui.label(
                    RichText::new(foot)
                        .size(11.0)
                        .color(theme::TEXT_FAINT),
                );

                if let Some(line) = &progress {
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            RichText::new(line.clone())
                                .size(11.5)
                                .color(theme::accent_strong()),
                        );
                    });
                }
                if let Some(line) = &error {
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(line.clone())
                            .size(11.0)
                            .color(theme::DANGER),
                    );
                }

                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if theme::dialog_button(ui, "取消", !busy && !running, 92.0).clicked() {
                        dismissed = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let label = if error.is_some() {
                            "重试".to_string()
                        } else if can_install {
                            format!("下载并安装 Java {}", major)
                        } else {
                            "打开下载页".to_string()
                        };
                        if theme::dialog_primary_button(ui, &label, !busy && !running, 150.0)
                            .clicked()
                        {
                            if can_install {
                                install = true;
                            } else {
                                open_page = true;
                            }
                        }
                        if mismatch
                            && !hopeless
                            && theme::dialog_button(ui, "仍用此 Java 启动", !busy && !running, 132.0)
                                .clicked()
                        {
                            use_anyway = true;
                        }
                    });
                });
            });
        if response.should_close() && !running {
            dismissed = true;
        }

        if install {
            aicraft_core::audit::action(format!("Java 版本不符：确认下载安装 Java {}", major));
            if mismatch {
                // 钉子留着的话，装完再启动会再撞上同一堵墙。
                if let Some(instance) = self.selected_version().map(|v| v.name.clone()) {
                    self.forget_pinned_java(&instance);
                }
            }
            if let Some(prompt) = self.java_prompt.as_mut() {
                prompt.progress = Some("正在准备…".to_string());
                prompt.error = None;
            }
            self.start_java_install(major);
        } else if use_anyway {
            aicraft_core::audit::action("Java 版本不符：按用户选择继续使用该 Java");
            // 只放行这一次：设置不动，下次启动还问。
            self.java_override = self.selected_version().map(|v| v.name.clone());
            self.java_prompt = None;
            self.start_launch();
        } else if open_page {
            aicraft_core::audit::action(format!("Java {} 不在自动下载范围：打开下载页", major));
            open_external_url(&format!(
                "https://adoptium.net/temurin/releases/?version={}",
                major
            ));
            // 弹窗留着：玩家装完回来还能看到自己是在解哪一桩事。
        } else if dismissed {
            aicraft_core::audit::action("Java 版本不符：暂不启动");
            self.java_prompt = None;
        }
    }

    /// 撤掉「指定的 Java」这条设置，让自动选择重新做决定。
    ///
    /// 只在玩家点「下载安装」时用：装完如果钉子还在，下一次启动
    /// 会再撞上同一个「版本对不上」，白白多问一遍。
    fn forget_pinned_java(&mut self, instance: &str) {
        let game_dir = PathBuf::from(&self.game_dir);
        let mut own = aicraft_core::instancecfg::load(&game_dir, instance);
        if own.follow_global {
            if self.settings.java_path.take().is_some() {
                if let Err(e) = self.settings.save(&settings_path()) {
                    logging::warn(format!("未能保存到设置：{}", e));
                }
                logging::info("设置中指定的 Java 已恢复为「自动选择」");
            }
        } else if own.java_path.take().is_some() {
            if let Err(e) = aicraft_core::instancecfg::save(&game_dir, instance, &own) {
                logging::warn(format!("未能保存到此实例的设置：{}", e));
            }
            logging::info(format!("{} 指定的 Java 已恢复为「自动选择」", instance));
        }
    }

    /// 下并装一份 Java，装完直接接着启动。
    fn start_java_install(&mut self, major: u32) {
        if self.busy.is_some() {
            return;
        }
        if let Some(entry) = self.selected_version() {
            self.java_retry = Some((entry.name.clone(), major));
        }
        let cancel = aicraft_core::cancel::CancelToken::new();
        self.cancel_token = Some(cancel.clone());
        self.spawn_task(format!("正在安装 Java {}", major), move |tx| {
            // 进度既进底部的进度面板（`LoaderPhase`），也进那张卡片
            // （`JavaInstalled` 之前卡片上要有话可看）。
            let tick = tx.clone();
            let report = move |stage: aicraft_core::javadl::Stage| {
                let _ = tick.send(TaskMsg::LoaderPhase(stage.label()));
            };
            let log_tx = tx.clone();
            let log = move |line: String| {
                let _ = log_tx.send(TaskMsg::Log(line));
            };
            let result = aicraft_core::javadl::install(major, &cancel, Arc::new(report), &log);
            let _ = tx.send(TaskMsg::JavaInstalled(result));
            Ok(())
        });
    }

    /// 把缺的那个父版本（原版）装上。
    fn install_missing_parent(&mut self, parent: String) {
        if self.busy.is_some() {
            return;
        }
        let game_dir = PathBuf::from(&self.game_dir);
        let mirror = self.settings.mirror;
        let concurrency = self.settings.concurrency;
        let limit_kbps = self.settings.download_limit_kbps;

        self.download_bytes = None;
        self.download_progress = Some((0, 0, 0));
        self.speed_bps = 0.0;
        self.last_tick_at = None;
        self.last_tick_bytes = 0;
        let cancel = aicraft_core::cancel::CancelToken::new();
        self.cancel_token = Some(cancel.clone());
        self.cancel_confirm = false;
        self.cancel_requested = false;
        // 取消时把这次装出来的目录一起删掉，别留半份原版。
        self.install_created = vec![parent.clone()];

        let label = format!("正在安装 {}", parent);
        self.spawn_task(label, move |tx| {
            do_install(
                &game_dir,
                &parent,
                &parent,
                &mirror,
                concurrency,
                limit_kbps,
                &cancel,
                &tx,
            )?;
            // `do_install` 末尾自己会发 `Installed`，这里补一句人话：
            // 刚才是为了修「缺底座」才装的，装完该说一声现在能启动了。
            let _ = tx.send(TaskMsg::Log(format!(
                "{} 已安装完成，返回主页再次点击「启动游戏」即可进入。",
                parent
            )));
            Ok(())
        });
    }

    /// 启动失败之后那张「为什么没起来」。
    ///
    /// 和别的弹窗不一样，这张**不设默认按钮、不自动关**：玩家要先读那几行，
    /// 才知道该去卸哪个模组。能做的只有三件事——去看日志、去看崩溃报告、知道。
    ///
    /// 只在日志里确实读出了东西时才存在。读不出来就永远不亮，
    /// 因为「游戏没能启动」这种没有信息量的弹窗比不弹更烦人。
    fn launch_issue_modal(&mut self, ctx: &egui::Context) {
        let Some(issue) = self.launch_issue.clone() else {
            return;
        };
        // 和启动弹窗一个节奏：先让后台把这一帧抓下来（此时弹窗还没画过），
        // 下一帧再铺糊图、摆弹窗。抓图没回来之前什么都不画 ——
        // 宁可慢半帧，也不要把弹窗自己磨进去。
        self.issue_veil.request(ctx);
        if !self.issue_veil.ready() {
            return;
        }
        self.issue_veil.paint(ctx);
        let pop = theme::dialog_pop(
            &mut self.issue_pop_at,
            self.settings.animate_ui,
            ctx,
        );
        let mut dismissed = false;
        let mut open_logs = false;
        let mut open_report = false;
        let mut open_crash_log = false;
        let mut copied = false;

        let response = egui::Modal::new(egui::Id::unique("aicraft-launch-issue"))
            .frame(theme::dialog_frame())
            // 弹窗自带的遮罩会被弹出缩放一起缩，屏幕上就多出一块缩水的黑框。
            // 这一层本来就有糊底在压暗，遮罩交白卷就好。
            .backdrop_color(egui::Color32::TRANSPARENT)
            .show(ctx, |ui| {
                ui.set_width(440.0);
                ui.label(RichText::new(issue.kind.title()).size(15.0).strong());
                ui.add_space(6.0);
                // 认出来的毛病顶替掉那句通用提示：它说的是「这一次到底怎么了」，
                // 而 hint 说的是「这一类问题一般怎么查」—— 有了前者，后者是啰嗦。
                // 认不出来就没有这一块，那句 hint 照常撑场。
                if let Some(said) = &issue.diagnosis {
                    ui.label(RichText::new(said).size(11.5).color(theme::TEXT));
                    // 报告里点名的那个模组 / 实体：玩家真正要动的就是它。
                    if let Some(blamed) = &issue.blamed {
                        ui.add_space(3.0);
                        ui.label(
                            RichText::new(format!("报告中点名：{}", blamed))
                                .monospace()
                                .size(11.0)
                                .color(theme::TEXT_WEAK),
                        );
                    }
                } else {
                    ui.label(
                        RichText::new(issue.kind.hint())
                            .size(11.5)
                            .color(theme::TEXT_WEAK),
                    );
                }
                ui.add_space(10.0);
                // 两类行给两种样式：`·` 开头的是明细，缩进、弱一档；
                // 其余是分组标题（「缺前置「sodium」，2 个模组都在等它」），
                // 要能一眼扫过去。整块糊成一片同色，玩家还是找不到该装哪个。
                ui.spacing_mut().item_spacing.y = 4.0;
                for line in &issue.details {
                    if let Some(rest) = line.strip_prefix('·') {
                        ui.horizontal(|ui| {
                            ui.add_space(12.0);
                            ui.label(
                                RichText::new(rest.trim())
                                    .size(11.5)
                                    .color(theme::TEXT_WEAK),
                            );
                        });
                    } else {
                        ui.label(RichText::new(line).size(12.0).color(theme::TEXT).strong());
                    }
                }

                if !issue.advice.is_empty() {
                    ui.add_space(12.0);
                    ui.label(
                        RichText::new("建议的处理方式")
                            .size(11.0)
                            .color(theme::TEXT_FAINT),
                    );
                    ui.add_space(4.0);
                    for line in &issue.advice {
                        ui.horizontal(|ui| {
                            ui.add_space(12.0);
                            ui.label(
                                RichText::new(format!("· {}", line))
                                    .size(11.5)
                                    .color(theme::TEXT_WEAK),
                            );
                        });
                    }
                }
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.add_space(14.0);
                // 两排：上面一排是「去哪儿看」，右下一排是「拿走 / 知道了」。
                // 五个按钮挤一排会让 440 宽的弹窗溢出，而按钮被截掉比少一个更糟。
                ui.horizontal(|ui| {
                    if issue.log_dir.is_some()
                        && theme::dialog_button(ui, "打开日志目录", true, 108.0).clicked()
                    {
                        open_logs = true;
                    }
                    // 「崩溃日志」= 这一次游戏的完整 latest.log，和上面的
                    // 「打开日志目录」（那一整个文件夹）不是一回事：出问题的人
                    // 要的是「把那一份发给我」，而不是让他自己在几十个文件里翻。
                    if issue.log_file.is_some()
                        && theme::dialog_button(ui, "崩溃日志", true, 92.0).clicked()
                    {
                        open_crash_log = true;
                    }
                    if issue.report.is_some()
                        && theme::dialog_button(ui, "崩溃报告", true, 92.0).clicked()
                    {
                        open_report = true;
                    }
                });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::dialog_primary_button(ui, "知道了", true, 92.0).clicked() {
                            dismissed = true;
                        }
                        // 「复制」把整张弹窗的内容拼成一段纯文本丢进剪贴板：
                        // 玩家要贴去别处问人的时候，不该让他一行一行手抄。
                        let label = if self.launch_issue_copied {
                            "已复制"
                        } else {
                            "复制详情"
                        };
                        if theme::dialog_button(ui, label, true, 92.0).clicked() && !copied {
                            copied = true;
                        }
                    });
                });
            });

        if let Some(pop) = pop {
            theme::pop_layer(
                ctx,
                egui::LayerId::new(
                    egui::Order::Foreground,
                    egui::Id::unique("aicraft-launch-issue"),
                ),
                response.response.rect.center(),
                pop,
            );
        }

        if response.should_close() {
            dismissed = true;
        }
        if open_logs && let Some(dir) = &issue.log_dir {
            open_in_explorer(dir);
        }
        if open_report && let Some(report) = &issue.report {
            open_in_explorer(report);
        }
        if open_crash_log && let Some(log) = &issue.log_file {
            open_in_explorer(log);
        }
        if copied {
            // 复制失败也不弹错：这一段本来就是给人看的，复制不了他还能自己选。
            self.launch_issue_copied = aicraft_core::clipboard::copy(&issue_report_text(&issue)).is_ok();
        }
        if dismissed {
            self.launch_issue = None;
            self.launch_issue_copied = false;
            self.issue_pop_at = Some(None);
            // 底图用完就扔：下一次启动失败要抓的是那一刻的界面，
            // 贴着上一次那张旧图只会看着像界面卡住了。
            self.issue_veil.reset();
        }
    }

    /// 缺父版本时的询问：要不要现在把它装上。
    fn missing_parent_modal(&mut self, ctx: &egui::Context, busy: bool) {
        let Some((instance, parent)) = self.parent_prompt.clone() else {
            return;
        };
        let mut confirmed = false;
        let mut dismissed = false;

        let response = egui::Modal::new(egui::Id::unique("aicraft-missing-parent"))
            .frame(theme::dialog_frame())
            .show(ctx, |ui| {
                ui.set_width(400.0);
                ui.label(RichText::new("缺少此版本所依赖的基础版本").size(15.0).strong());
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!(
                        "{} 是安装在 {} 之上的加载器，启动时需要 {} 的清单、库与资源文件。",
                        instance, parent, parent
                    ))
                    .size(11.5)
                    .color(theme::TEXT_WEAK),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!(
                        "当前 versions/{}/ 中缺少这份清单，启动将无法完成。",
                        parent
                    ))
                    .size(11.5)
                    .color(theme::WARN),
                );
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    if theme::dialog_button(ui, "取消", !busy, 92.0).clicked() {
                        dismissed = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::dialog_primary_button(
                            ui,
                            &format!("装上 {}", parent),
                            !busy,
                            120.0,
                        )
                        .clicked()
                        {
                            confirmed = true;
                        }
                    });
                });
            });

        if response.should_close() {
            dismissed = true;
        }
        if confirmed {
            aicraft_core::audit::action(format!("缺底座：确认安装 {}", parent));
            self.parent_prompt = None;
            self.install_missing_parent(parent);
        } else if dismissed {
            self.parent_prompt = None;
        }
    }

    /// 校验并补全缺失文件（下载）。
    ///
    /// 复用 `do_verify` 的校验逻辑，再对发现的问题调用 core 的下载器。
    /// 进度通过 channel 回传，主线程据此刷新进度条。
    fn start_repair(&mut self, instance: &str) {
        let Some(entry) = self
            .versions
            .iter()
            .find(|v| v.name == instance)
            .cloned()
        else {
            return;
        };
        let game_dir = PathBuf::from(&self.game_dir);
        let mirror = self.settings.mirror;
        let concurrency = self.settings.concurrency;
        let limit_kbps = self.settings.download_limit_kbps;
        self.download_bytes = None;
        self.download_progress = Some((0, 0, 0));

        self.spawn_task(format!("正在补全 {}", entry.name), move |tx| {
            do_repair(&game_dir, &entry, &mirror, concurrency, limit_kbps, &tx)
        });
    }

    /// 拉取官方版本清单（可安装的版本）。
    ///
    /// 一次拿全量（正式版 + 快照 + 远古版，约一千条），交给这一页按需筛选；
    /// 只保留界面要展示的字段，别把整份 JSON 留在内存里。
    ///
    /// **这条通道刻意不走 `spawn_task`。** `spawn_task` 会占住全局 `busy`，
    /// 而界面里所有动作按钮（启动游戏、校验资源、管理……）都是拿 `!busy` 决定
    /// 灰不灰的 —— 拉清单既不写盘也不碰游戏目录，凭什么让整台启动器停手。
    /// 它自己的进行中状态由 `version_mgr.fetching` 表示，只影响这一页。
    fn start_fetch_manifest(&mut self) {
        if self.version_mgr.fetching {
            return;
        }
        self.version_mgr.begin_fetch();
        let mirror = self.settings.mirror;
        let (tx, rx) = mpsc::channel();
        self.manifest_rx = Some(rx);
        std::thread::spawn(move || {
            let result = aicraft_core::transport::fetch_text(
                &mirror.rewrite(aicraft_core::install::VERSION_MANIFEST_URL),
            )
            .map_err(|e| format!("获取版本清单失败: {}", e))
            .and_then(|text| {
                aicraft_core::install::parse_manifest(&text)
                    .map_err(|e| format!("解析版本清单失败: {}", e))
            })
            .map(|manifest| {
                (
                    manifest
                        .versions
                        .iter()
                        .map(|v| versions::Entry {
                            id: v.id.clone(),
                            kind: v.version_type.clone(),
                            time: v.release_time.clone(),
                        })
                        .collect::<Vec<_>>(),
                    manifest.latest_release.clone(),
                )
            });
            let _ = tx.send(match result {
                Ok((releases, latest)) => {
                    let latest = latest.unwrap_or_else(|| "?".to_string());
                    logging::info(format!(
                        "可安装版本 {} 个（最新正式版 {}）",
                        releases.len(),
                        latest
                    ));
                    Ok(releases)
                }
                Err(e) => {
                    logging::warn(e.clone());
                    Err(e)
                }
            });
        });
    }

    /// 收拉清单的结果。成功就换上新列表，失败就记日志并把「获取中」收回来。
    fn poll_manifest(&mut self) {
        let Some(rx) = self.manifest_rx.take() else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(releases)) => {
                self.version_mgr.set_entries(releases);
                self.manifest_rx = None;
            }
            Ok(Err(e)) => {
                logging::warn(e);
                self.version_mgr.fail_fetch();
                self.manifest_rx = None;
            }
            Err(TryRecvError::Empty) => self.manifest_rx = Some(rx),
            Err(TryRecvError::Disconnected) => {
                // 线程没送回任何东西就没了（panic）。别让「获取中」永远转下去。
                logging::warn("获取版本清单的后台线程意外结束");
                self.version_mgr.fail_fetch();
                self.manifest_rx = None;
            }
        }
    }

    /// 向 Modrinth 搜一次模组。
    ///
    /// 和拉官方清单一样单开一条通道：这个请求被玩家连点（换筛选、翻页），
    /// 挂到全局 `busy` 上会让「启动游戏」跟着变灰。
    fn start_search_mods(&mut self) {
        if self.modrinth_rx.is_some() {
            return;
        }
        self.resources.loading = true;
        // 占位卡从这一刻开始进场：每搜一次都重播一遍，
        // 玩家改完筛选能看见「确实重新问了」，而不是一张一直挂着的空卡。
        self.resources.loading_at = Some(theme::Clock::new());
        self.resources.error = None;
        let spec = self.resources.query_spec();
        self.resources.searching = Some(spec.kind);
        let (tx, rx) = mpsc::channel();
        self.modrinth_rx = Some(rx);
        std::thread::spawn(move || {
            let result = aicraft_core::transport::fetch_text(&spec.url())
                .map_err(|e| format!("连不上 Modrinth: {}", e))
                .and_then(|text| aicraft_core::modrinth::parse_search(&text))
                .inspect_err(|e| logging::warn(e.clone()));
            let _ = tx.send(result);
        });
    }

    /// 给升级对话框取一份「这一版下的加载器版本」。
    ///
    /// 单独开一条线程，不碰全局 `busy`：这是玩家刚点完版本号、下一页的下拉框
    /// 正在准备，占住 `busy` 会让底部那颗「下一步」跟着灰几秒，像是点坏了。
    fn start_fetch_upgrade_versions(
        &mut self,
        kind: aicraft_core::loader::LoaderKind,
        game_version: String,
    ) {
        if self.upgrade_versions_rx.is_some() {
            return;
        }
        let mirror = self.loader_mirror(kind);
        let gv = game_version.clone();
        let (tx, rx) = mpsc::channel();
        self.upgrade_versions_rx = Some(rx);
        std::thread::spawn(move || {
            let list = aicraft_core::loader::list_versions(kind, &gv, mirror);
            let _ = tx.send((kind, gv, list));
        });
    }

    /// 收加载器版本清单。
    fn poll_upgrade_versions(&mut self) {
        let Some(rx) = self.upgrade_versions_rx.take() else {
            return;
        };
        match rx.try_recv() {
            Ok((kind, gv, Ok(list))) => {
                if let Some(state) = self.manage.as_mut() {
                    state.set_upgrade_versions(kind, gv, list);
                }
            }
            Ok((kind, gv, Err(e))) => {
                if let Some(state) = self.manage.as_mut() {
                    state.fail_upgrade_versions(kind, gv, e);
                }
            }
            Err(TryRecvError::Empty) => self.upgrade_versions_rx = Some(rx),
            Err(TryRecvError::Disconnected) => {
                // 线程没送回来就没了（panic）。不收手的话对话框会永远停在「正在获取」。
                logging::warn("取加载器版本的后台线程意外结束");
                if let Some(state) = self.manage.as_mut()
                    && let Some(draft) = state.upgrade.as_mut()
                {
                    draft.loading = false;
                }
            }
        }
    }

    /// 收搜索的结果。
    fn poll_modrinth(&mut self) {
        let Some(rx) = self.modrinth_rx.take() else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok((hits, total))) => {
                self.resources.loading = false;
                // 迟到的旧结果：中途换了看的东西（模组 → 光影包），这一份
                // 已经不该显示了。丢掉并立刻按新条件重搜一次。
                if self.resources.searching != Some(self.resources.kind) {
                    self.resources.searching = None;
                    if self.resources.needs_fetch() {
                        self.start_search_mods();
                    }
                    return;
                }
                logging::info(format!(
                    "Modrinth 命中 {} 个{}",
                    total,
                    self.resources.kind.unit()
                ));
                self.resources.searched = self.resources.searching;
                self.resources.hits = hits;
                // 新的一批结果到了，逐行进场从头播一次。
                self.resources.reveal_at = Some(theme::Clock::new());
                self.resources.total = total;
                self.resources.error = None;
            }
            Ok(Err(e)) => {
                self.resources.loading = false;
                // 出错也算「这一轮结束了」，否则每帧都会自动重试，
                // 断网时等于对着服务端连打
                self.resources.searched = self.resources.searching;
                self.resources.hits.clear();
                self.resources.total = 0;
                self.resources.error = Some(e);
            }
            Err(TryRecvError::Empty) => self.modrinth_rx = Some(rx),
            Err(TryRecvError::Disconnected) => {
                logging::warn("搜索模组的后台线程意外结束");
                self.resources.loading = false;
                self.resources.error = Some("搜索中断，请点击刷新重试".to_string());
            }
        }
    }

    /// 打开某个模组的详情页：详情与版本分两路取，谁先到先显示谁。
    /// 进一个模组的详情页。
    ///
    /// `from` 非空表示是从某个前置点过来的：返回时回到那个模组，而不是搜索结果。
    fn open_mod_detail_from(
        &mut self,
        project: String,
        title: String,
        from: Option<(String, String)>,
    ) {
        let view = match from {
            Some(from) => resources::DetailView::new_from(project.clone(), title, from),
            None => resources::DetailView::new(project.clone(), title),
        };
        self.resources.detail = Some(view);
        // 抬头那张卡片从这一刻开始往下落。详情是子页，换页时重置的
        // `head_drop_at` 只跟着页面走，点进模组不会动它，所以另记一份。
        self.resources.detail_head_at = Some(theme::Clock::new());
        let (tx, rx) = mpsc::channel();
        self.detail_rx = Some(rx);
        // 版本列表要按「现在看的是哪一类」过扩展名：模组收 jar，
        // 资源包与光影包收 zip。
        let kind = self.resources.kind;
        // 目标实例与游戏目录要在起线程之前抄一份：线程里没有 `self`，
        // 而「前置装了没有」得去那个实例的 mods/ 里看一眼。
        let target = self.resources.target.clone();
        let game_dir = PathBuf::from(&self.game_dir);
        std::thread::spawn(move || {
            let detail = aicraft_core::modrinth::fetch_detail(&project)
                .and_then(|text| aicraft_core::modrinth::parse_detail(&text))
                .inspect_err(|e| logging::warn(e.clone()));
            let _ = tx.send(DetailMsg::Info(Box::new(detail)));

            let versions = aicraft_core::modrinth::fetch_versions(&project)
                .and_then(|text| aicraft_core::modrinth::parse_versions(&text, kind))
                .inspect_err(|e| logging::warn(e.clone()));
            // 前置的名字要在版本列表回来之后才知道要问谁，所以顺序不能换。
            let wanted: Vec<String> = match &versions {
                Ok(list) => resources::required_ids(list),
                Err(_) => Vec::new(),
            };
            let installed = match target.as_deref() {
                Some(name) => installed_mod_names(&game_dir, name),
                None => Vec::new(),
            };
            let _ = tx.send(DetailMsg::Versions(versions));
            if !wanted.is_empty() {
                let ids: Vec<&str> = wanted.iter().map(String::as_str).collect();
                let hits = aicraft_core::modrinth::fetch_projects(&ids)
                    .and_then(|text| aicraft_core::modrinth::parse_projects(&text))
                    .inspect_err(|e| logging::warn(e.clone()))
                    .unwrap_or_default();
                let named: Vec<(String, aicraft_core::modrinth::ModHit)> = wanted
                    .into_iter()
                    .filter_map(|id| hits.iter().find(|hit| hit.id == id).map(|hit| (id, hit.clone())))
                    .collect();
                let _ = tx.send(DetailMsg::Deps(named, installed));
            }
        });
    }

    /// 收详情页的两路结果。
    fn poll_mod_detail(&mut self) {
        let Some(rx) = self.detail_rx.take() else {
            return;
        };
        let mut keep = true;
        loop {
            match rx.try_recv() {
                Ok(DetailMsg::Info(inner)) => match *inner {
                    Ok(detail) => {
                        // 详情可能按 slug 打开（搜索框里能直接填 slug，
                        // 调试口子也是），也可能按项目 id 打开。两种都认，
                        // 认下来之后统一记成 id —— 版本列表、安装、前置
                        // 都是按 id 走的。
                        if let Some(view) = self.resources.detail.as_mut()
                            && (view.project == detail.id || view.project == detail.slug)
                        {
                            view.project = detail.id.clone();
                            view.detail = Some(detail);
                        }
                    }
                    Err(e) => {
                        if let Some(view) = self.resources.detail.as_mut() {
                            view.error = Some(e);
                        }
                    }
                },
                Ok(DetailMsg::Versions(Ok(versions))) => {
                    if let Some(view) = self.resources.detail.as_mut() {
                        view.versions = Some(versions);
                    }
                }
                Ok(DetailMsg::Versions(Err(e))) => {
                    if let Some(view) = self.resources.detail.as_mut() {
                        view.error = Some(e);
                    }
                }
                Ok(DetailMsg::Deps(hits, installed)) => {
                    if let Some(view) = self.resources.detail.as_mut() {
                        let hits: Vec<aicraft_core::modrinth::ModHit> =
                            hits.into_iter().map(|(_, hit)| hit).collect();
                        view.fill_required(hits, &installed);
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    keep = false;
                    break;
                }
            }
        }
        if keep {
            self.detail_rx = Some(rx);
        } else {
            // 线程没了还没送到，别让详情页永远转圈
            if let Some(view) = self.resources.detail.as_mut()
                && view.detail.is_none() {
                view.error = Some("获取模组详情时连接中断，请返回后重新进入".to_string());
            }
        }
    }

    /// 把详情页里选中的那一版排进下载队列（版本由玩家指定，不再按加载器猜）。
    /// `chinese` 非空时，盘上那个 jar 会叫 `[中文名]原名.jar`。
    ///
    /// 这里不再检查 `busy`：队列里每份文件自己一条线程，排进来就完事，
    /// 剩下的事每帧由 `pump_downloads` 按上限放行。
    fn start_install_file(
        &mut self,
        file: aicraft_core::modrinth::ModFile,
        chinese: Option<String>,
    ) {
        let Some(target) = self.resources.target.clone() else {
            self.resources.notice = Some(("尚无可用实例，请先安装游戏版本".to_string(), false));
            return;
        };
        let kind = self.resources.kind;
        let game_dir = PathBuf::from(&self.game_dir);
        let dir =
            aicraft_core::modrinth::content_dir(&game_dir, &target, kind.dir().unwrap_or("mods"));
        let dest = dir.join(aicraft_core::modrinth::titled_filename(
            &file.filename,
            chinese.as_deref(),
        ));
        let want = queue::Request::new(file, kind)
            .into_instance(&target)
            .titled(chinese);
        self.enqueue_or_ask(want, dest);
    }

    /// 把详情页里选中的数据包装进当前存档。
    ///
    /// 数据包和模组的落点不一样：它进的是 <实例>/saves/<存档>/datapacks/，
    /// 所以这里除了实例还要再拿一次存档名。
    fn start_install_datapack(&mut self, file: aicraft_core::modrinth::ModFile) {
        let Some(target) = self.resources.target.clone() else {
            self.resources.notice = Some(("尚无可用实例，请先安装游戏版本".to_string(), false));
            return;
        };
        let Some(world) = self.resources.world.clone() else {
            self.resources.notice = Some(("尚无存档，请先启动一次游戏以生成".to_string(), false));
            return;
        };
        let game_dir = PathBuf::from(&self.game_dir);
        let dest =
            aicraft_core::modrinth::datapack_dir(&game_dir, &target, &world).join(&file.filename);
        let want = queue::Request::new(file, aicraft_core::modrinth::ProjectKind::Datapack)
            .into_instance(&target)
            .into_world(&world);
        self.enqueue_or_ask(want, dest);
    }
    /// 下载详情页里选中的那一版整合包，下完自动送去导入。
    ///
    /// 整合包不能像模组那样「下到 mods/ 里就完事」：它是整个实例的蓝图。
    /// 所以先落到暂存目录，再由 Finished 之后的那一步交给 take_pack_file，
    /// 读清单、让玩家确认实例名，然后才真正开铺。
    fn start_download_pack(&mut self, file: aicraft_core::modrinth::ModFile) {
        let staging = aicraft_core::settings::data_dir().join("downloads");
        let dest = staging.join("整合包").join(&file.filename);
        let want = queue::Request::new(file, aicraft_core::modrinth::ProjectKind::Modpack);
        self.enqueue_or_ask(want, dest);
    }

    /// 落点上已经躺着一个同名文件时，先问一句要不要换掉，再决定排不排队。
    ///
    /// 不问直接排的话，下载器会把「文件已经在、校验也对」当成成功并跳过，
    /// 界面上就是「点了下载，什么都没发生」—— 玩家点的那一下被静悄悄吞了。
    fn enqueue_or_ask(&mut self, want: queue::Request, dest: PathBuf) {
        if !want.replace
            && let Some(existing) = existing_file(&dest)
        {
            self.pending_replace = Some(ReplaceAsk {
                old_path: dest.parent().map(|dir| dir.join(&existing)).unwrap_or_default(),
                want,
                existing,
                dest,
            });
            return;
        }
        self.push_download(want);
    }

    /// 真正把一份文件交给下载，顺手记一行日志。
    ///
    /// 模组（[`download_via_task`]）改走新的「模组下载」任务窗口：默认缩在左下角徽标、
    /// 点开是统一的任务窗口（真实字节进度 / 速度 / 取消）；其余资源仍进旧队列与旧面板。
    fn push_download(&mut self, want: queue::Request) {
        let filename = want.file.filename.clone();
        let where_to = match (&want.target, &want.world) {
            (Some(target), Some(world)) => format!("（装进 {} 的存档 {}）", target, world),
            (Some(target), None) => format!("（装进 {}）", target),
            _ => String::new(),
        };
        aicraft_core::audit::action(format!("资源下载：下载 {}{}", filename, where_to));
        if download_via_task(want.kind) {
            self.push_mod_download(want);
            return;
        }
        match self.downloads.push(want) {
            Ok(_) => {
                logging::info(format!("下载队列：收下 {}{}", filename, where_to));
                self.resources.notice = None;
            }
            Err(why) => self.resources.notice = Some((why, false)),
        }
    }

    /// 把一份模组下载交给「模组下载」任务窗口（默认缩在左下角徽标）。
    ///
    /// - 已有模组下载在跑：并进同一份列表排队，保持当前最小化 / 展开状态（不弹大窗口）；
    /// - 当前是检查更新 / 更新下载：不覆盖、不合并，只给一句提示；
    /// - 旧的下载已在完成停留：先收起，再开新的一轮；
    /// - 同一 url 已在本轮里排队或正在下：不重复入队。
    fn push_mod_download(&mut self, want: queue::Request) {
        if self.mod_downloads.holds(&want.file.url) {
            self.resources.notice = Some(("该文件已在下载队列中".to_string(), false));
            return;
        }
        let entry = mod_download_entry(self.update_tasks.kind(), self.update_tasks.is_running());
        if entry == ModDownloadEntry::Blocked {
            self.resources.notice = Some((
                "当前有模组更新任务正在进行，请等待完成或取消后再下载".to_string(),
                false,
            ));
            return;
        }
        let Some((task_file, job)) = mod_download_job(&want, 0) else {
            self.resources.notice =
                Some(("尚无可用的实例，请先安装游戏版本".to_string(), false));
            return;
        };
        match entry {
            ModDownloadEntry::Append => {
                // 只收运行中的 Download 视图：上面的 entry 刚判过。
                if let Some(first) = self.update_tasks.append_download(vec![task_file]) {
                    let job = ModDownloadJob { index: first, ..job };
                    logging::info(format!(
                        "下载队列：收下 {}（装进 {}）",
                        job.filename, job.target
                    ));
                    self.mod_downloads.push(job);
                    self.resources.notice = None;
                }
            }
            ModDownloadEntry::Start => self.start_mod_download_task(task_file, job),
            ModDownloadEntry::Blocked => {}
        }
    }

    /// 开一轮新的「模组下载」任务：收掉可能还在完成停留的旧任务，新窗口默认最小化。
    fn start_mod_download_task(&mut self, task_file: update_task::TaskFile, job: ModDownloadJob) {
        // 旧任务若还在完成停留：先收起（推进代号，旧消息作废）。
        self.update_tasks.close();
        self.mod_download_rx = None;
        self.mod_downloads.clear();
        let (generation, cancel) = self.update_tasks.begin_download(vec![task_file]);
        self.mod_downloads.generation = Some(generation);
        self.mod_downloads.cancel = Some(cancel);
        let job = ModDownloadJob { index: 0, ..job };
        logging::info(format!(
            "下载队列：收下 {}（装进 {}）",
            job.filename, job.target
        ));
        self.mod_downloads.push(job);
        self.resources.notice = None;
    }

    /// 模组下载：没有文件线程在跑时，从排队里取下一份起线程（一次只跑一份，对应窗口里的单活动行）。
    ///
    /// 起线程前先把这一行标成活动行（`on_update_file`），窗口同一帧就能对上号；
    /// 每个文件用独立的通道（`mod_download_rx`），不走全局 `rx`、不占 `busy`——
    /// 下载期间玩家仍可四处浏览、继续点下载（追加）或取消。
    fn pump_mod_downloads(&mut self) {
        if self.mod_downloads.active.is_some() {
            return;
        }
        let (Some(generation), Some(cancel)) = (
            self.mod_downloads.generation,
            self.mod_downloads.cancel.clone(),
        ) else {
            return;
        };
        let Some(job) = self.mod_downloads.next_pending() else {
            return;
        };
        self.update_tasks
            .on_update_file(generation, job.index, &job.filename, job.file.size);
        let (tx, rx) = mpsc::channel();
        self.mod_download_rx = Some(rx);
        let game_dir = PathBuf::from(&self.game_dir);
        let index = job.index;
        let target = job.target.clone();
        let file = job.file.clone();
        let chinese = job.chinese.clone();
        let replace = job.replace;
        std::thread::spawn(move || {
            let bytes_tx = tx.clone();
            let report = move |bytes: u64| {
                let _ = bytes_tx.send(TaskMsg::ModUpdateBytes { generation, bytes });
            };
            let watcher = aicraft_core::modrinth::Watcher {
                on_bytes: Some(&report),
                cancel: Some(&cancel),
                replace,
            };
            let result = aicraft_core::modrinth::install_file(
                &game_dir,
                &target,
                aicraft_core::modrinth::ProjectKind::Mod,
                &file,
                chinese.as_deref(),
                watcher,
            );
            let _ = tx.send(TaskMsg::ModDownloadDone {
                generation,
                index,
                result,
            });
        });
    }

    /// 收模组下载当前文件的线程消息：字节喂给任务窗口，结束消息做落盘后的收尾。
    fn poll_mod_download(&mut self, now: f64) {
        let Some(rx) = self.mod_download_rx.take() else {
            return;
        };
        let mut messages = Vec::new();
        let mut disconnected = false;
        loop {
            match rx.try_recv() {
                Ok(msg) => messages.push(msg),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
        if !disconnected {
            self.mod_download_rx = Some(rx);
        }
        let mut done_seen = false;
        for msg in messages {
            match msg {
                TaskMsg::ModUpdateBytes { generation, bytes } => {
                    self.update_tasks.on_update_bytes(generation, bytes, now);
                }
                TaskMsg::ModDownloadDone {
                    generation,
                    index,
                    result,
                } => {
                    done_seen = true;
                    self.finish_mod_download_file(generation, index, result);
                }
                _ => {}
            }
        }
        if disconnected && !done_seen {
            // 线程没发结束消息就退了：把当前这一行当失败收尾，别让徽标一直转。
            if let (Some(generation), Some(index)) = (
                self.mod_downloads.generation,
                self.mod_downloads.active.as_ref().map(|job| job.index),
            ) {
                self.finish_mod_download_file(
                    generation,
                    index,
                    Err("下载线程意外终止".to_string()),
                );
            }
        }
    }

    /// 当前这一份模组下载结束：成功则清旧文件、刷新管理页、记日志；失败保留失败行并记日志。
    /// 还有排队的由下一帧 `pump_mod_downloads` 派发；都结束了就收尾。
    fn finish_mod_download_file(
        &mut self,
        generation: u64,
        index: usize,
        result: Result<PathBuf, String>,
    ) {
        let current = self.mod_downloads.generation == Some(generation)
            && self
                .mod_downloads
                .active
                .as_ref()
                .is_some_and(|job| job.index == index);
        if !current {
            // 取消 / 过期消息：不认，也不碰新任务的状态。
            return;
        }
        let Some(job) = self.mod_downloads.take_active() else {
            return;
        };
        match result {
            Ok(dest) => {
                if !self.update_tasks.on_update_done(generation, index, true) {
                    return;
                }
                self.mod_downloads.done += 1;
                // 新的已经落地，才轮到删旧的：先删的话下载一失败玩家就白丢一个模组。
                // 删不掉不算下载失败（可能被游戏占着），只记一行警告。
                if let Some(old) = job.obsolete.as_deref()
                    && old != dest
                {
                    let old_name = old.file_name().and_then(|n| n.to_str()).unwrap_or("?");
                    match std::fs::remove_file(old) {
                        Ok(()) => logging::info(format!("替换完成，旧的那份 {old_name} 已经删掉")),
                        Err(error) => logging::warn(format!("旧文件 {old_name} 删除失败：{error}")),
                    }
                }
                logging::info(format!(
                    "模组下载完成：{} → {}",
                    job.file.filename,
                    dest.display()
                ));
                // 装进实例的模组要马上在「管理」页看得见。
                if let Some(state) = self.manage.as_mut() {
                    state.reload(Path::new(&self.game_dir));
                }
            }
            Err(error) => {
                if !self.update_tasks.on_update_done(generation, index, false) {
                    return;
                }
                self.mod_downloads.failed += 1;
                logging::warn(format!("模组下载失败：{}：{error}", job.filename));
            }
        }
        if self.mod_downloads.pending.is_empty() {
            self.finish_mod_download_task(generation);
        }
    }

    /// 一轮模组下载的所有文件都结束了：收下结果（最小化时徽标直接消失；展开时进入
    /// 0.75s 完成停留），清掉排队状态并给资源页一句完成提示。
    fn finish_mod_download_task(&mut self, generation: u64) {
        let accepted = self.update_tasks.accept_downloaded(generation);
        self.mod_download_rx = None;
        let (done, failed) = (self.mod_downloads.done, self.mod_downloads.failed);
        self.mod_downloads.clear();
        if !accepted {
            return;
        }
        logging::info(format!("模组下载结束：完成 {done} 个，失败 {failed} 个"));
        self.resources.notice = Some(mod_download_notice(done, failed));
    }

    /// 收整合包清单的读取结果。
    fn poll_pack(&mut self) {
        let Some(rx) = self.pack_rx.take() else {
            return;
        };
        match rx.try_recv() {
            Ok((path, Ok(manifest))) => {
                logging::info(format!("整合包清单：{}", manifest.summary()));
                self.pack.ready(path, manifest);
            }
            Ok((path, Err(error))) => {
                logging::warn(format!("读整合包失败：{}", error));
                self.pack.fail(path, error);
            }
            Err(TryRecvError::Empty) => self.pack_rx = Some(rx),
            Err(TryRecvError::Disconnected) => {
                logging::warn("读整合包的线程意外结束");
                if let Some(path) = self.pack.reading.clone() {
                    self.pack.fail(path, "读取整合包时后台线程退出".to_string());
                }
            }
        }
    }

    /// 收到一个要导入的文件：非整合包就当场说清楚，是的话起线程读清单。
    ///
    /// 读 zip 要几百毫秒，放主线程会让窗口僵一下——而拖拽正好是「松手之后
    /// 期待马上有反应」的动作，卡住的感觉最明显。
    fn take_pack_file(&mut self, path: PathBuf) {
        if self.busy.is_some() {
            self.pack
                .fail(path, "当前有其他任务正在执行，请等待完成后再导入".to_string());
            return;
        }
        if !packui::looks_like_pack(&path) {
            self.pack.fail(
                path,
                "仅支持 .mrpack 与 .zip。其他文件即使更改后缀也无法安装。".to_string(),
            );
            return;
        }
        if !self.pack.begin(path.clone()) {
            return;
        }
        aicraft_core::audit::action(format!(
            "整合包：读取 {}",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("整合包")
        ));
        self.pack_rx = Some(packui::spawn_read(path));
    }

    /// 整合包确认之后真正开装。
    fn start_pack_import(&mut self, instance: String) {
        let Some(packui::Stage::Ready(ready)) = self.pack.stage.take() else {
            return;
        };
        let packui::Ready {
            archive, manifest, ..
        } = *ready;
        if self.busy.is_some() {
            self.pack.close();
            return;
        }

        let game_dir = PathBuf::from(&self.game_dir);
        let mirror = self.settings.mirror;
        let loader_mirror = match manifest.loader.as_ref().map(|(kind, _)| *kind) {
            Some(aicraft_core::loader::LoaderKind::Fabric) => self.settings.fabric_mirror,
            Some(aicraft_core::loader::LoaderKind::Forge) => self.settings.forge_mirror,
            Some(aicraft_core::loader::LoaderKind::NeoForge) => self.settings.neoforge_mirror,
            None => mirror,
        };
        let concurrency = self.settings.concurrency;
        let limit_kbps = self.settings.download_limit_kbps;
        let cancel = aicraft_core::cancel::CancelToken::new();
        self.cancel_token = Some(cancel.clone());
        self.cancel_confirm = false;
        self.cancel_requested = false;
        self.install_created = vec![instance.clone()];
        self.download_progress = None;
        self.loader_phase = None;
        self.launch_phase = None;
        self.speed_bps = 0.0;
        self.last_tick_at = None;
        self.last_tick_bytes = 0;

        let summary = manifest.summary();
        aicraft_core::audit::action(format!("整合包：开始导入 {} → {}", summary, instance));
        let label = format!("正在导入整合包 {}", manifest.name);
        self.spawn_task(label, move |tx| {
            let send_line = |line: &str| {
                let _ = tx.send(TaskMsg::Log(line.to_string()));
            };
            send_line(&format!("导入整合包：{}", summary));
            send_line(&format!("装成实例 {}", instance));

            let tx_progress = tx.clone();
            let on_progress = move |event: aicraft_core::modpack::PackProgress| {
                let msg = match event {
                    aicraft_core::modpack::PackProgress::Stage(text) => TaskMsg::LoaderPhase(text),
                    aicraft_core::modpack::PackProgress::Install { done, total, bytes } => {
                        TaskMsg::Progress { done, total, bytes }
                    }
                    aicraft_core::modpack::PackProgress::Pack { done, total } => {
                        TaskMsg::Progress {
                            done,
                            total,
                            bytes: 0,
                        }
                    }
                    aicraft_core::modpack::PackProgress::Loader(event) => match event {
                        aicraft_core::loader::LoaderProgress::Tick { done, total, bytes } => {
                            TaskMsg::LoaderTick { done, total, bytes }
                        }
                        aicraft_core::loader::LoaderProgress::Working(text) => {
                            TaskMsg::LoaderPhase(text)
                        }
                    },
                };
                let _ = tx_progress.send(msg);
            };

            let config = aicraft_core::modpack::ImportConfig {
                game_dir: &game_dir,
                instance: &instance,
                mirror,
                loader_mirror,
                concurrency,
                limit_kbps,
                cancel: &cancel,
            };
            let send = send_line;
            let report = aicraft_core::modpack::import_pack(
                &archive,
                &config,
                &on_progress,
                |line: &str| send(line),
            )?;

            if report.cancelled {
                send("导入被取消了");
                let _ = tx.send(TaskMsg::Finished(Ok(())));
                return Ok(());
            }
            send(&format!(
                "完成：{} 个文件在包里，{} 个从网上下载",
                report.overrides, report.downloaded
            ));
            for (path, reason) in &report.failures {
                send(&format!("未能下载 {}：{}", path, reason));
            }
            // 记下「这一份是从包里来的」：整合包自己写着游戏版本与加载器，
            // 那套组合是打包的人验过的，管理页据此把这两项锁住。
            // 写在 import_pack 之后：导入失败时不该留下这个标记。
            let mut config = aicraft_core::instancecfg::load(&game_dir, &instance);
            if !config.from_pack {
                config.from_pack = true;
                if let Err(e) = aicraft_core::instancecfg::save(&game_dir, &instance, &config) {
                    send(&format!("未能记录此实例的来源（不影响游戏）：{}", e));
                }
            }
            // 装好了，暂存的那份包就没用了：它动辄几百兆，留着白占地方。
            // 只在这里删——取消或失败时要留着，玩家重试不用再下一遍。
            aicraft_core::modrinth::discard_pack(&archive);
            let _ = tx.send(TaskMsg::Installed);
            Ok(())
        });
    }

    /// 「资源下载」页。
    fn resources_page(&mut self, ui: &mut egui::Ui, busy: bool) {
        if !self.resources.open {
            self.resources.open = true;
            if self.resources.needs_fetch() {
                self.start_search_mods();
            }
        }
        // 版本筛选要列官方全部正式版，所以这一页也得有一份清单。
        //
        // `needs_fetch` 看的是「进过页 / 拉过 / 正在拉」，这里顺手把
        // `open` 打开：玩家可能压根没进过「下载版本」页，直接从侧栏点到
        // 这里 —— 清单只有那一页才会去拉，不在这里补一次，版本下拉就永远
        // 只有本机装过的那几个。
        if !self.version_mgr.loaded && !self.version_mgr.fetching && self.busy.is_none() {
            self.version_mgr.open = true;
            self.start_fetch_manifest();
        }
        // 二级目录里切了类别之后，新的一类是空的，进来立刻补一次
        if self.resources.needs_fetch() {
            self.start_search_mods();
        }
        let game_dir = PathBuf::from(&self.game_dir);
        // 实例名单直接来自上次扫描的结果，不再每帧去读一遍 versions 目录：
        // `rescan()` 的过滤条件与 `installed_instances` 一致（目录 + 同名 json，按名字排），
        // 而它只在启动、安装完、手动刷新时才跑。唯一的差别是清单读不出来的实例会少一个，
        // 那种实例本来也装不进东西。
        let instances: Vec<String> = self.versions.iter().map(|e| e.name.clone()).collect();
        // 详情页要知道「要装进去的那个实例是什么游戏版本、什么加载器」，
        // 好把能装的版本排到前面打上标记。target 要到第一次 `pick_target`
        // 之后才定下来，所以在这里补，而不是开详情页那一刻；`hint_target`
        // 记着这份提示属于哪一份实例，换了目标才重读盘（详情页里自己换的、
        // 主页换的、旧实例被删了都算），认不出版本也不会每帧重读。
        self.resources.sync_detail_hints(&game_dir);
        let busy_hint = self.busy.clone();
        let busy_arg = if busy { busy_hint.as_deref() } else { None };
        // 主页选中的那个版本就是「我常玩的那个」，第一次进资源下载时
        // 默认装到它里面，省得每次都要在下拉里再点一遍。
        let preferred = self.selected_version().map(|entry| entry.name.clone());
        // 页头那张卡（标题 + 两排筛选）整块从上往下落，
        // 和「下载版本」「版本列表」是同一套节奏。
        let head = theme::head_elapsed(&mut self.head_drop_at, self.settings.animate_ui, ui.ctx());
        // 数据包要挑存档：列表跟着当前安装目标那个实例的 saves/ 走。
        let worlds = match self.resources.target.as_ref() {
            Some(target) if self.resources.kind.installs_into_world() => {
                aicraft_core::modrinth::list_worlds(&PathBuf::from(&self.game_dir), target)
            }
            _ => Vec::new(),
        };
        let action = resources::page(
            ui,
            &mut self.resources,
            resources::Targets {
                instances: &instances,
                worlds: &worlds,
                releases: &self.version_mgr.entries,
            },
            preferred.as_deref(),
            busy_arg,
            self.settings.animate_ui,
            head,
        );
        if let Some(action) = &action {
            aicraft_core::audit::action(action.describe());
        }
        match action {
            Some(resources::Action::Search(_)) => self.start_search_mods(),
            Some(resources::Action::OpenDetail(project, title)) => {
                // 详情页开着时点「去下载」＝从当前这一页跳过去，记下来处好返回。
                let from = self
                    .resources
                    .detail
                    .as_ref()
                    .map(|view| (view.project.clone(), view.title.clone()));
                self.open_mod_detail_from(project, title, from)
            }
            Some(resources::Action::CloseDetail) => {
                self.resources.detail = None;
            }
            Some(resources::Action::BackDetail(project, title)) => {
                self.open_mod_detail_from(project, title, None)
            }
            Some(resources::Action::RetryDetail(project, title, from)) => {
                self.open_mod_detail_from(project, title, from)
            }
            Some(resources::Action::PickTarget(name)) => {
                // 详情页里换了安装目标：钉住新实例，版本提示按它重算，
                // 详情页里手选的筛选与分组开合一并清掉，推荐跟着新实例走。
                // `choose_target` 还会把存档清空，下一帧按新实例的 saves/ 重挑。
                self.resources.choose_target(&name);
                self.resources.sync_detail_hints(&game_dir);
                // 前置那几行「实例里已经有」是按旧实例的 mods/ 标的，顺手换过来。
                if let Some(view) = self.resources.detail.as_mut() {
                    let installed = installed_mod_names(&game_dir, &name);
                    view.refresh_required_installed(&installed);
                }
            }
            Some(resources::Action::InstallFile(file, chinese)) => {
                self.start_install_file(file, chinese)
            }
            Some(resources::Action::InstallDatapack(file)) => {
                self.start_install_datapack(file)
            }
            Some(resources::Action::DownloadPack(file)) => self.start_download_pack(file),
            Some(resources::Action::OpenUrl(url)) => open_external_url(&url),
            None => {}
        }
        // 这一帧刚登记了缺图标：下一帧 `logic` 才去取，得先把界面叫醒。
        if self.resources.icons.has_pending() {
            ui.ctx().request_repaint();
        }
    }

    /// 下载并安装指定官方版本。
    ///
    /// 「下载版本」页只给官方版本号，落盘目录名在这里现算：同名目录已经
    /// 存在就自动往后排（`26.2` → `26.2-2` …），所以同一版本可以装很多份，
    /// 而界面上不需要为此多一个输入框。
    fn start_install(
        &mut self,
        official_id: String,
        instance: String,
        loader: Option<wizard::Choice>,
    ) {
        if self.busy.is_some() {
            return;
        }
        let game_dir = PathBuf::from(&self.game_dir);
        let mirror = self.settings.mirror;
        let concurrency = self.settings.concurrency;
        let limit_kbps = self.settings.download_limit_kbps;
        let loader_mirror = loader.as_ref().map(|c| self.loader_mirror(c.kind));

        // 选了加载器时，原版必须以官方名占住 `versions/<官方版本号>/`。
        // 玩家要是把实例名也留成官方版本号（默认就是），加载器清单就会写进
        // 同一个目录，把原版那一百多个库换掉。让加载器那一层自动换个名字，
        // 与盘上现成的 `26.3-Fabric`、`1.21-Fabric` 保持同一套写法。
        let asked_name = instance.clone();
        let instance =
            Self::loader_instance_name(&official_id, &instance, loader.as_ref().map(|c| c.kind));
        let renamed = instance != asked_name;

        aicraft_core::audit::action(match &loader {
            Some(c) => format!(
                "安装：{} 装成 {}（{} {}）",
                official_id,
                instance,
                c.kind.label(),
                c.version
            ),
            None => format!("安装：{} 装成 {}", official_id, instance),
        });

        // 选了加载器时，原版必须以官方名装好：Forge/NeoForge 的清单里写着
        // `inheritsFrom: 1.20.1`，父版本不在就启动不了；Fabric 同理。
        // 玩家起的名字留给加载器那一层。
        let base_instance = if loader.is_some() {
            official_id.clone()
        } else {
            instance.clone()
        };

        self.download_bytes = None;
        self.download_progress = Some((0, 0, 0));
        self.version_mgr.installing = Some(instance.clone());

        // 进度弹窗与取消都靠这一组字段。令牌先建好，闭包里拿一份克隆。
        let cancel = aicraft_core::cancel::CancelToken::new();
        self.cancel_token = Some(cancel.clone());
        self.cancel_confirm = false;
        self.cancel_requested = false;
        self.speed_bps = 0.0;
        self.last_tick_at = None;
        self.last_tick_bytes = 0;
        self.install_created.clear();
        let needs_base = !aicraft_core::install::is_installed(&game_dir, &base_instance);
        if needs_base {
            self.install_created.push(base_instance.clone());
        }

        let label = match &loader {
            Some(choice) => format!(
                "正在安装 {}（{} {}）",
                instance,
                choice.kind.label(),
                choice.version
            ),
            None if instance == official_id => format!("正在安装 {}", official_id),
            None => format!("正在安装 {}（官方 {}）", instance, official_id),
        };

        self.spawn_task(label, move |tx| {
            let send = |msg: String| {
                let _ = tx.send(TaskMsg::Log(msg));
            };
            // 加载器阶段的进度走另一条通道：它有「能算比例」和「算不出来」
            // 两种状态，混进 TaskMsg::Progress 会让底部进度条一直卡在 100%。
            let send_progress = |ev: aicraft_core::loader::LoaderProgress| {
                let msg = match ev {
                    aicraft_core::loader::LoaderProgress::Tick { done, total, bytes } => {
                        TaskMsg::LoaderTick { done, total, bytes }
                    }
                    aicraft_core::loader::LoaderProgress::Working(text) => {
                        TaskMsg::LoaderPhase(text)
                    }
                };
                let _ = tx.send(msg);
            };
            let mut send_line = |line: &str| {
                let _ = tx.send(TaskMsg::Log(line.to_string()));
            };

            // 换了名字得说一声：玩家在弹窗里写的是「26.4」，盘上却冒出
            // 「26.4-Fabric」，不解释一句就成了「它怎么没听我的」。
            if renamed {
                send(format!(
                    "实例名「{}」与官方版本号相同，已改用「{}」：原版清单留在 versions/{}",
                    asked_name, instance, official_id
                ));
            }

            // 第一步：原版。选了加载器时它已经装过就不必再下 600 MB。
            if needs_base {
                do_install(
                    &game_dir,
                    &official_id,
                    &base_instance,
                    &mirror,
                    concurrency,
                    limit_kbps,
                    &cancel,
                    &tx,
                )?;
            } else {
                send(format!("原版 {} 已经就位，跳过", base_instance));
            }

            // 第二步：加载器（可选）
            if let Some(choice) = loader {
                let lm = loader_mirror.unwrap_or(mirror);
                send(format!(
                    "开始装 {} {}（源：{}）",
                    choice.kind.label(),
                    choice.version,
                    lm.label()
                ));
                let outcome = match choice.kind {
                    aicraft_core::loader::LoaderKind::Fabric => {
                        aicraft_core::loader::install_fabric(
                            &game_dir,
                            &official_id,
                            &choice.version,
                            &lm,
                            concurrency,
                            Some(&instance),
                            &cancel,
                            &send_progress,
                            &mut send_line,
                        )
                    }
                    aicraft_core::loader::LoaderKind::Forge => aicraft_core::loader::install_forge(
                        &game_dir,
                        &official_id,
                        &choice.version,
                        lm,
                        Some(&instance),
                        &cancel,
                        &send_progress,
                        &mut send_line,
                    ),
                    aicraft_core::loader::LoaderKind::NeoForge => {
                        aicraft_core::loader::install_neoforge(
                            &game_dir,
                            &choice.version,
                            lm,
                            Some(&instance),
                            &cancel,
                            &send_progress,
                            &mut send_line,
                        )
                    }
                };
                let outcome = outcome?;
                // 加载器被取消时它会回一个空实例名，这时候再往下走，就会拿空串
                // 去装 Fabric API（会落进 .minecraft/mods 而不是实例目录），
                // 还会打出一行「装好了：versions/」这种骗人的日志。
                if outcome.cancelled || cancel.is_cancelled() {
                    return Ok(());
                }
                send(format!(
                    "{} 装好了：versions/{}",
                    choice.kind.label(),
                    outcome.instance
                ));

                if choice.with_fabric_api && choice.kind == aicraft_core::loader::LoaderKind::Fabric
                {
                    match aicraft_core::loader::install_fabric_api(
                        &game_dir,
                        &outcome.instance,
                        &official_id,
                        &cancel,
                        &mut send_line,
                    ) {
                        Ok(Some(path)) => send(format!("Fabric API 也放好了：{}", path.display())),
                        Ok(None) => {}
                        Err(e) => send(format!(
                            "Fabric API 未能安装，不影响启动，之后可手动放入 mods/：{}",
                            e
                        )),
                    }
                }
            }

            let _ = tx.send(TaskMsg::Installed);
            Ok(())
        });
    }

    /// 加载器该装进哪个目录。
    ///
    /// 原版必须留在 `versions/<官方版本号>/`，加载器清单要是也写进去，
    /// 原版那一百多个库就会被换成加载器自己的几条（`load_chain` 会把
    /// 「父版本就是自己」的那一层过滤掉，压平之后不可逆）。所以撞名时
    /// 自动加后缀，跟盘上现成的 `26.3-Fabric`、`1.21-Fabric` 同一套写法。
    ///
    /// 没选加载器时不改名：原版本来就该叫官方版本号。
    fn loader_instance_name(
        official_id: &str,
        asked: &str,
        kind: Option<aicraft_core::loader::LoaderKind>,
    ) -> String {
        match kind {
            Some(kind) if asked == official_id => format!("{}-{}", official_id, kind.label()),
            _ => asked.to_string(),
        }
    }

    /// 某个加载器该用哪个源。
    ///
    /// 三种加载器的源是分开选的：它们的端点、镜像覆盖度、失败方式都不一样，
    /// 用一个全局开关绑在一起反而会互相拖累（比如 Fabric 镜像很稳，NeoForge
    /// 的 maven 镜像时不时抽风）。
    fn loader_mirror(&self, kind: aicraft_core::loader::LoaderKind) -> aicraft_core::Mirror {
        match kind {
            aicraft_core::loader::LoaderKind::Fabric => self.settings.fabric_mirror,
            aicraft_core::loader::LoaderKind::Forge => self.settings.forge_mirror,
            aicraft_core::loader::LoaderKind::NeoForge => self.settings.neoforge_mirror,
        }
    }

    /// 拉某个加载器对某个游戏版本的可用版本列表。
    fn start_fetch_loader_versions(
        &mut self,
        game_version: String,
        kind: aicraft_core::loader::LoaderKind,
    ) {
        if self.busy.is_some() {
            return;
        }
        aicraft_core::audit::action(format!(
            "安装向导：给 {} 挑 {} 版本",
            game_version,
            kind.label()
        ));
        let gv = game_version.clone();
        let loader_mirror = self.loader_mirror(kind);
        self.spawn_task(
            format!("正在获取 {} 的 {} 版本", game_version, kind.label()),
            move |tx| {
                match aicraft_core::loader::list_versions(kind, &gv, loader_mirror) {
                    Ok(list) => {
                        let _ = tx.send(TaskMsg::Log(format!(
                            "{} 有 {} 个 {} 版本",
                            gv,
                            list.len(),
                            kind.label()
                        )));
                        let _ = tx.send(TaskMsg::LoaderVersions {
                            game_version: gv,
                            kind,
                            list,
                        });
                    }
                    Err(e) => {
                        let _ = tx.send(TaskMsg::LoaderFailed(e));
                    }
                }
                Ok(())
            },
        );
    }

    /// 切到「下载版本」页；清单还没拉过就顺手拉一次。
    ///
    /// 以前这里是打开一个独立窗口，现在改成页面：和「版本列表」共用右边那片区域，
    /// 切换时视线不用跟着窗口跑。
    fn open_versions(&mut self) {
        self.page = Page::Download;
        self.version_mgr.open = true;
        if self.version_mgr.needs_fetch() && self.busy.is_none() {
            self.start_fetch_manifest();
        }
    }

    /// 删除一个已安装版本。
    ///
    /// 删的是 `versions/<id>` 这一整层。隔离实例的存档就在里面，所以确认按钮上
    /// 会写明白「存档会一起走」；但不再一刀切禁止删除——默认开隔离之后，任何
    /// 版本跑过一次就带上实例标记，禁止删除等于让「删除版本」形同虚设。
    fn delete_version(&mut self, version_id: String) {
        let game_dir = PathBuf::from(&self.game_dir);
        let isolated = aicraft_core::detect_mode(&game_dir, &version_id)
            == aicraft_core::InstanceMode::Isolated;
        let dir = aicraft_core::instance::version_dir(&game_dir, &version_id);
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => {
                if isolated {
                    logging::warn(format!(
                        "已删除 {}（隔离实例，versions/{}/ 中的存档、模组与配置一并删除）",
                        version_id, version_id
                    ));
                } else {
                    logging::info(format!("已删除 {}（{}）", version_id, dir.display()));
                }
                self.rescan();
            }
            Err(e) => logging::warn(format!("删除 {} 失败: {}", version_id, e)),
        }
    }

    /// 取消之后把这次安装留下的东西清掉。
    ///
    /// 只删「这一次产生的」：本次新建的实例目录，以及下载途中留下的 `.part`
    /// 半截文件。已经下完整的库与资源留着 —— 它们按内容寻址，下次装同一个
    /// 版本会直接跳过，删了反而白下。
    fn drop_install_leftovers(&mut self) {
        let game_dir = PathBuf::from(self.game_dir.trim());
        let mut removed = 0usize;
        for name in std::mem::take(&mut self.install_created) {
            let dir = game_dir.join("versions").join(&name);
            if dir.is_dir() && std::fs::remove_dir_all(&dir).is_ok() {
                removed += 1;
            }
        }
        removed += remove_part_files(&game_dir);
        if removed > 0 {
            logging::info(format!("取消安装：已清理本次下载遗留的 {} 处内容", removed));
        } else {
            logging::info("取消安装：没有找到需要清理的文件");
        }
    }

    /// 进入「管理」页（从版本列表进来的，返回时回版本列表）。
    fn open_manage(&mut self, version: &str) {
        self.open_manage_from(version, false);
    }

    /// 进入「管理」页，并记下来路。
    ///
    /// 第二个参数说的是「左上角那颗返回该回哪儿」：从首页标题旁的齿轮进来
    /// 的，退出去还是首页；从版本列表点「管理」进来的，退出去回版本列表。
    /// 管理页盖住整个窗口时侧栏是藏着的，看不出页号，所以这一笔得自己记。
    fn open_manage_from(&mut self, version: &str, from_home: bool) {
        if self.busy.is_some() {
            return;
        }
        // 真正打开管理页了：上一趟「下载模组」留下的待用落点到此为止。
        // 资源页绕回来时由 `open_manage_back_to_mods` 先把落点读出来再调这里。
        self.resources_detour.clear();
        // 这一次修复之前装出来的版本手里没有实例标记，管理页会把它们当成
        // 共享实例，模组就装到 `.minecraft/mods` 去了。开关开着就顺手补上。
        isolate_on_install(
            &PathBuf::from(&self.game_dir),
            version,
            self.settings.isolate_instances,
        );
        let mut state = manage::State::new(Path::new(&self.game_dir), version);
        state.from_home = from_home;
        // 管理页整页盖住主界面：启动时那次侧栏滑入到此为止，之后返回不再重播。
        self.side_nav.cover();
        self.manage = Some(state);
        logging::info(format!("打开 {} 的管理页", version));
    }

    /// 从「资源下载」退回管理页：落到刚才离开的那一栏，并恢复来时的底层页。
    ///
    /// 玩家是从模组列表点「下载模组」过去的，回来还该看见那一列 ——
    /// 落在「概览」上会让人以为模组列表没了，还得再点一次。
    ///
    /// `return_page` 是离开管理页前存下的落点（见 [`ResourcesDetour`]）；
    /// 从首页齿轮来的落点是 [`Page::Home`]，`from_home` 要一起恢复成真，
    /// 否则关闭管理页时 `page_after_manage_close(false)` 不会把页号改回首页，
    /// 而 `self.page` 还停在 `DownloadMods` 改成的资源页上。
    fn open_manage_back_to_mods(&mut self, version: &str, return_page: Option<Page>) {
        let (return_page, from_home) = restored_manage_origin(return_page);
        self.open_manage_from(version, from_home);
        // 忙的时候 `open_manage_from` 不会打开管理页：页号留在原地，别把
        // 资源页提前换掉（待用落点也还留着）。
        if self.manage.is_none() {
            return;
        }
        self.page = return_page;
        if let Some(state) = self.manage.as_mut() {
            state.section = manage::Section::Mods;
        }
    }

    /// 离开管理页：收起那一层，落到 `target`（`None` 表示页号不动），
    /// 并让主界面的整套进场从头播一遍。
    ///
    /// 这里必须手动起一次，不能指望 `page_fade` 的换页判断：管理页盖住
    /// 整个窗口时那一支根本不会跑（它住在「主界面才画」的分支里），
    /// 而进出管理页又从不改 `self.page` —— 于是 `fade_mark` 一直等于
    /// `page`，点「返回」时淡入、页头落位、逐项进场一条都不重播，
    /// 主界面是「啪」地整块换回来的。
    ///
    /// `fade_whole` 置真：管理页开着时正文也一起藏着，回来时它和侧栏
    /// 都是「重新出现」的那一块，只淡侧栏会让正文硬生生跳出来。
    ///
    /// 侧栏不播启动时那次从左沿外滑入：主界面导航从管理页左栏这一刻的宽度
    /// 收到 146、文字同步淡入（[`SidebarMotion::return_from`]）。底板保持实心，
    /// 淡的只是字与控件，收窄的过程才看得清。
    fn leave_manage(&mut self, target: Option<Page>) {
        // 管理页左栏此刻的宽度：正常是 178；若刚进来还在长途中就是当时的值，
        // 返程从这里接着收，不从 178 重起。
        let from = self
            .manage
            .as_ref()
            .map_or(ACCOUNT_NAV_W, manage::nav_width_now);
        self.manage = None;
        if let Some(page) = target {
            self.page = page;
        }
        // 这一趟转场由本函数全权负责：把 `fade_mark` 对齐，`page_fade` 的
        // 换页分支就不会再插手 —— 它一插手就会把 `fade_whole` 抹回 false，
        // 侧栏于是硬跳出来，正是这里要避免的那一截。
        self.fade_mark = self.page;
        self.fade_whole = true;
        // 侧栏重新出现：宽度从上一块左栏的宽度收到 146，文字同步淡入。
        self.side_nav.return_from(from);
        restart_entrance(
            &mut self.fade_start,
            &mut self.head_drop_at,
            &mut self.rows_reveal_at,
            &mut self.dirs_reveal_at,
            &mut self.settings_reveal_at,
            &mut self.personalize_reveal_at,
            &mut self.version_mgr.reveal_at,
        );
    }

    /// 管理页交回来的动作。
    /// 按文件指纹去 Modrinth 问一遍哪些模组有新版本。
    ///
    /// 这一步只读、不改盘，所以可以放心跑；结果收进 `manage.updates`，
    /// 界面上每一行才决定要不要亮「更新」按钮。
    fn start_check_updates(&mut self) {
        let Some(state) = self.manage.as_mut() else {
            return;
        };
        if self.busy.is_some() {
            return;
        }
        // 任务窗口里已经有任务（比如正在下载模组）：不覆盖，提示稍后再试。
        if let Some(kind) = self.update_tasks.kind() {
            let text = match kind {
                update_task::TaskKind::Download => {
                    "当前有模组下载任务正在进行，请等待完成或取消后再试"
                }
                _ => "当前有模组任务正在进行，请稍候再试",
            };
            state.update_notice = Some((text.to_string(), true));
            return;
        }
        // 停用的模组不问：它这一趟不加载，问了也是白问一遍 Modrinth，
        // 而且列表里那一行本来就不该冒出「更新」。
        let targets: Vec<(PathBuf, String)> = state
            .mods
            .iter()
            .filter(|m| !aicraft_core::instance::is_disabled(&m.path))
            .map(|m| {
                let name = m
                    .path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default()
                    .to_string();
                (m.path.clone(), name)
            })
            .collect();
        if targets.is_empty() {
            return;
        }
        let names: Vec<String> = targets.iter().map(|(_, name)| name.clone()).collect();
        let files: Vec<PathBuf> = targets.into_iter().map(|(path, _)| path).collect();
        // 只问「这份实例能装的那些」：Fabric 实例不该被建议装 Forge 版
        let loaders: Vec<String> = state
            .loader
            .as_ref()
            .map(|(kind, _)| vec![kind.id().to_string()])
            .unwrap_or_default();
        let game_version = state.mc_version.clone();
        state.update_busy = Some("正在检查更新…".to_string());
        state.update_notice = None;
        let (generation, cancel) = self.update_tasks.begin_check(names);
        logging::info(format!(
            "检查 {} 个模组的更新（{} / {}）",
            files.len(),
            game_version,
            loaders.join(",")
        ));
        self.spawn_task("检查模组更新".to_string(), move |tx| {
            let progress_tx = tx.clone();
            let outcome = aicraft_core::modupdate::scan_with_progress(
                &files,
                &loaders,
                &game_version,
                &cancel,
                |_, _, _| {},
                move |event| {
                    let _ = progress_tx.send(TaskMsg::ModScanProgress { generation, event });
                },
            );
            if outcome.cancelled || cancel.is_cancelled() {
                // 用户取消：半截结果不送回界面，也不写进 updates。
                return Ok(());
            }
            let _ = tx.send(TaskMsg::ModUpdates {
                generation,
                list: outcome.checks,
            });
            Ok(())
        });
    }

    /// 更新一个（列表里那一枚箭头键）。
    fn start_update_mods(&mut self, only: Option<PathBuf>) {
        let picks: Vec<PathBuf> = match &only {
            Some(path) => vec![path.clone()],
            None => match self.manage.as_ref() {
                Some(state) => state.updates.iter().map(|c| c.path.clone()).collect(),
                None => return,
            },
        };
        self.start_update_picked(&picks);
    }

    /// 更新挑出来的这几个。
    ///
    /// 传进来的是路径，不是 `Check`：勾选表开着的时候后台可能刚重扫过一遍，
    /// `Check` 里的 `latest` 会换。到这儿再按路径回 `updates` 里捞当前那一份，
    /// 捞不到的跳过 —— 那个模组可能已经被手动换掉了，不该拿旧数据去覆盖。
    fn start_update_picked(&mut self, paths: &[PathBuf]) {
        let Some(state) = self.manage.as_mut() else {
            return;
        };
        if self.busy.is_some() {
            return;
        }
        // 任务窗口里已经有任务（比如正在下载模组）：不覆盖，提示稍后再试。
        if let Some(kind) = self.update_tasks.kind() {
            let text = match kind {
                update_task::TaskKind::Download => {
                    "当前有模组下载任务正在进行，请等待完成或取消后再试"
                }
                _ => "当前有模组任务正在进行，请稍候再试",
            };
            state.update_notice = Some((text.to_string(), true));
            return;
        }
        let picks: Vec<aicraft_core::modupdate::Check> = state
            .updates
            .iter()
            .filter(|c| paths.iter().any(|p| p == &c.path) && c.latest.is_some())
            .cloned()
            .collect();
        if picks.is_empty() {
            return;
        }
        let total = picks.len();
        // 窗口里显示新文件名（带中文前缀）与文件大小：下载进度按真实字节 / 大小画。
        let files: Vec<update_task::TaskFile> = picks
            .iter()
            .filter_map(|check| {
                let latest = check.latest.as_ref()?;
                let chinese = check
                    .slug
                    .as_deref()
                    .and_then(aicraft_core::modzh::file_label);
                Some(update_task::TaskFile {
                    filename: aicraft_core::modrinth::titled_filename(
                        &latest.file.filename,
                        chinese.as_deref(),
                    ),
                    total_bytes: latest.file.size,
                })
            })
            .collect();
        state.update_pick = None;
        state.update_busy = Some(if total == 1 {
            "正在更新 1 个模组…".to_string()
        } else {
            format!("正在更新 {} 个模组…", total)
        });
        state.update_notice = None;
        let (generation, cancel) = self.update_tasks.begin_update(files.clone());
        self.spawn_task(format!("更新 {} 个模组", total), move |tx| {
            let mut done = 0usize;
            let mut failed: Vec<String> = Vec::new();
            for (index, check) in picks.iter().enumerate() {
                if cancel.is_cancelled() {
                    return Ok(());
                }
                let Some(latest) = check.latest.as_ref() else {
                    continue;
                };
                // 新版落盘时也要带上中文前缀；旧文件没前缀，名字必然不同，
                // 于是自动走「装好新的再删旧的」那条路。
                let chinese = check
                    .slug
                    .as_deref()
                    .and_then(aicraft_core::modzh::file_label);
                let filename = files
                    .get(index)
                    .map(|file| file.filename.clone())
                    .unwrap_or_else(|| check.filename.clone());
                let _ = tx.send(TaskMsg::ModUpdateFile {
                    generation,
                    index,
                    filename,
                    total_bytes: latest.file.size,
                });
                let bytes_tx = tx.clone();
                let on_bytes = move |bytes: u64| {
                    let _ = bytes_tx.send(TaskMsg::ModUpdateBytes { generation, bytes });
                };
                match aicraft_core::modupdate::replace_with_progress(
                    &check.path,
                    latest,
                    chinese.as_deref(),
                    &cancel,
                    Some(&on_bytes),
                ) {
                    Ok(dest) => {
                        done += 1;
                        let _ = tx.send(TaskMsg::ModUpdateDone {
                            generation,
                            index,
                            ok: true,
                        });
                        let _ = tx.send(TaskMsg::Log(format!(
                            "{} → {}",
                            check.filename,
                            dest.file_name().and_then(|n| n.to_str()).unwrap_or("?")
                        )));
                    }
                    // 用户取消：当前文件不算失败，也不发送把取消当成功的完成态。
                    Err(e) if e.is_cancelled() || cancel.is_cancelled() => return Ok(()),
                    Err(e) => {
                        failed.push(format!("{}: {}", check.filename, e));
                        let _ = tx.send(TaskMsg::ModUpdateDone {
                            generation,
                            index,
                            ok: false,
                        });
                    }
                }
            }
            if cancel.is_cancelled() {
                return Ok(());
            }
            let _ = tx.send(TaskMsg::ModUpdated { generation, done, failed });
            Ok(())
        });
    }

    /// 用户点了任务窗口的「取消 / 关闭」。
    ///
    /// 还在跑：令牌置位、丢弃旧接收端、清掉全局 `busy` 与 `update_busy`、写中性提示；
    /// 不碰 `state.updates` —— 取消更新后原有待更新列表还在，可直接重试或重新勾选。
    /// 完成停留期间：只收起窗口，后台已经结束，没有令牌可置位。
    fn cancel_update_task(&mut self) {
        match self.update_tasks.cancel() {
            update_task::CancelOutcome::Cancelled(kind) => {
                // 旧线程的 Finished 可能还在路上：丢掉旧接收端，免得它清掉新一轮的 busy。
                self.rx = None;
                self.busy = None;
                match kind {
                    update_task::TaskKind::Download => {
                        // 模组下载：不再派发排队的文件，丢掉当前线程的接收端（迟到消息按代号丢弃）。
                        // 已经落盘的文件保留；正在下的一半留在 .part 里，不会当成正式 jar。
                        // 不碰管理页的 update_notice：取消下载与更新检查是两件事。
                        self.mod_download_rx = None;
                        self.mod_downloads.clear();
                        self.resources.notice = Some(("已取消下载".to_string(), true));
                        logging::info("已取消下载");
                    }
                    update_task::TaskKind::Check | update_task::TaskKind::Update => {
                        let text = match kind {
                            update_task::TaskKind::Check => "已取消检查更新",
                            _ => "已取消更新",
                        };
                        if let Some(state) = self.manage.as_mut() {
                            state.update_busy = None;
                            state.update_notice = Some((text.to_string(), true));
                        }
                        logging::info(text);
                    }
                }
            }
            // 完成停留期间收起窗口：后台已经结束（下载的排队状态在收尾时已清空），没有令牌可置位。
            update_task::CancelOutcome::Dismissed | update_task::CancelOutcome::None => {}
        }
    }

    fn handle_manage(&mut self, action: manage::Action) {
        aicraft_core::audit::action(action.describe());
        match action {
            manage::Action::Close => {
                // 从哪儿进来就回哪儿去。
                let from_home = self.manage.as_ref().is_some_and(|state| state.from_home);
                self.leave_manage(page_after_manage_close(from_home));
            }
            manage::Action::Reload => {
                if let Some(state) = self.manage.as_mut() {
                    state.reload(Path::new(&self.game_dir));
                }
            }
            manage::Action::OpenFolder(path) => open_in_explorer(&path),
            // 模组信息气泡里那三条链接：交给系统浏览器，别在进程里开网页控件。
            manage::Action::OpenUrl(url) => open_external_url(&url),
            manage::Action::Flatten => {
                let Some(state) = self.manage.as_ref() else {
                    return;
                };
                let instance = state.version.clone();
                let game_dir = PathBuf::from(&self.game_dir);
                match aicraft_core::flatten::rewrite_instance(&game_dir, &instance) {
                    Ok(0) => logging::info(format!("{} 本身即为自包含结构，无需处理", instance)),
                    Ok(bytes) => {
                        logging::info(format!("{} 的清单已压平（{} 字节）", instance, bytes))
                    }
                    Err(e) => logging::warn(format!("{} 清单压平失败：{}", instance, e)),
                }
                if let Some(state) = self.manage.as_mut() {
                    state.refresh_identity(&game_dir);
                }
            }
            manage::Action::DeleteInstance => {
                // 删除的确认框住在主界面上：先退出管理页，再把待删项摆出来。
                // 管理页还开着时它会被那一层盖住，玩家会以为点了没反应。
                let Some(state) = self.manage.as_ref() else {
                    return;
                };
                let instance = state.version.clone();
                if let Some(i) = self.versions.iter().position(|v| v.name == instance) {
                    self.select_version(i);
                }
                // 落在版本列表上：删完那一眼要看见它已经不在列表里了，
                // 回首页只会看到「当前版本」被换成了别的，反而莫名其妙。
                self.leave_manage(Some(Page::Versions));
                self.pending_remove = Some(instance);
            }
            manage::Action::VerifyResources => {
                let Some(state) = self.manage.as_ref() else {
                    return;
                };
                let instance = state.version.clone();
                self.start_verify(&instance);
            }
            manage::Action::Delete(path) => {
                let shown = path.display().to_string();
                match aicraft_core::instance::remove_item(&path) {
                    Ok(()) => {
                        logging::info(format!("已删除 {}", shown));
                        if let Some(state) = self.manage.as_mut() {
                            state.reload(Path::new(&self.game_dir));
                        }
                    }
                    Err(e) => logging::warn(format!("删除 {} 失败: {}", shown, e)),
                }
            }
            manage::Action::ToggleMod { path, enabled } => {
                let shown = path.display().to_string();
                match aicraft_core::instance::set_mod_enabled(&path, enabled) {
                    Ok(_) => {
                        logging::info(format!(
                            "已{} {}",
                            if enabled { "启用" } else { "停用" },
                            shown
                        ));
                        // 重扫：文件名变了，列表里那一行的路径也跟着变了，
                        // 不重扫的话下一次点开关会去改一个已经不存在的文件。
                        if let Some(state) = self.manage.as_mut() {
                            state.reload(Path::new(&self.game_dir));
                        }
                    }
                    Err(e) => logging::warn(format!(
                        "{} {} 失败：{}",
                        if enabled { "启用" } else { "停用" },
                        shown,
                        e
                    )),
                }
            }
            manage::Action::SaveGameConfig(config) => {
                let Some(state) = self.manage.as_ref() else {
                    return;
                };
                let instance = state.version.clone();
                let game_dir = PathBuf::from(&self.game_dir);
                match aicraft_core::instancecfg::save(&game_dir, &instance, &config) {
                    Ok(()) => {
                        logging::info(format!("{} 的游戏设置已保存", instance));
                        if let Some(state) = self.manage.as_mut() {
                            state.game = (*config).clone();
                        }
                    }
                    Err(e) => logging::warn(format!("{} 的游戏设置保存失败：{}", instance, e)),
                }
            }
            manage::Action::ExportPack {
                format,
                name,
                version,
                include,
            } => self.choose_export_path(format, &name, &version, &include),
            manage::Action::DownloadMods {
                instance,
                game_version,
                loader,
            } => {
                // 离开管理页之前先记下：管理页关闭后该落回哪一页。下面
                // `leave_manage(Some(Page::Resources))` 会把 `self.page` 改成
                // 资源页，不先存的话从版本列表/目录列表进来的底层页就丢了；
                // 从首页齿轮进来的则仍该回首页。
                let from_home = self.manage.as_ref().is_some_and(|state| state.from_home);
                self.resources_detour.remember(from_home, self.page);
                // 跳出管理页，落到资源下载页：装到哪一份、筛哪个版本和加载器
                // 都由 `aim_at_instance` 一次定好，列表那一帧就会按新条件去搜。
                self.leave_manage(Some(Page::Resources));
                self.resources
                    .aim_at_instance(&instance, &game_version, loader);
                if self.resources.needs_fetch() {
                    self.start_search_mods();
                }
            }
            manage::Action::CheckUpdates => self.start_check_updates(),
            manage::Action::UpdateMod(path) => self.start_update_mods(Some(path)),
            manage::Action::UpdatePicked(paths) => self.start_update_picked(&paths),
            manage::Action::LoadLoaderVersions(kind) => {
                // 「在加载」由页面在发动作前置好，这里只管发请求。
                let Some(state) = self.manage.as_ref() else {
                    return;
                };
                let mc_version = state.mc_version.clone();
                let mirror = self.loader_mirror(kind);
                self.spawn_task(
                    format!("正在获取 {} 的 {} 版本", mc_version, kind.label()),
                    move |tx| match aicraft_core::loader::list_versions(kind, &mc_version, mirror) {
                        Ok(list) => {
                            let _ = tx.send(TaskMsg::LoaderVersions {
                                game_version: mc_version,
                                kind,
                                list,
                            });
                            Ok(())
                        }
                        Err(e) => {
                            let _ = tx.send(TaskMsg::LoaderFailed(e));
                            Ok(())
                        }
                    },
                );
            }
            manage::Action::SwitchLoader { kind, version } => {
                let Some(state) = self.manage.as_ref() else {
                    return;
                };
                let instance = state.version.clone();
                let mc_version = state.mc_version.clone();
                let game_dir = PathBuf::from(&self.game_dir);
                let mirror = self.loader_mirror(kind);
                let concurrency = self.settings.concurrency;
                let label = format!("{} {}", kind.label(), version);
                // 换加载器同样会往这一层写 `inheritsFrom`：换完要靠父版本
                // 提供主类、库和素材。父版本不在盘上就别白换一遍——
                // 26.3-Fabric 当初就是换完之后才发现底座没了。
                if !aicraft_core::install::is_installed(&game_dir, &mc_version) {
                    logging::warn(format!(
                        "{} 的基础文件位于 {}，但 {} 未安装：请先安装后再更换加载器",
                        instance, mc_version, mc_version
                    ));
                    self.parent_prompt = Some((instance.clone(), mc_version.clone()));
                    return;
                }
                self.manage_switch = Some((instance.clone(), label.clone()));
                // 换加载器一样要能看见进度：Forge/NeoForge 这条路上要跑安装器，
                // 没有进度的话界面就只剩一个转圈，玩家分不清是在干活还是卡死。
                self.download_bytes = None;
                self.download_progress = Some((0, 0, 0));
                self.loader_phase = None;
                self.speed_bps = 0.0;
                self.last_tick_at = None;
                self.last_tick_bytes = 0;
                self.spawn_task(format!("正在装 {}", label), move |tx| {
                    let mut send = |line: &str| {
                        let _ = tx.send(TaskMsg::Log(line.to_string()));
                    };
                    let send_progress = |ev: aicraft_core::loader::LoaderProgress| {
                        let msg = match ev {
                            aicraft_core::loader::LoaderProgress::Tick { done, total, bytes } => {
                                TaskMsg::LoaderTick { done, total, bytes }
                            }
                            aicraft_core::loader::LoaderProgress::Working(text) => {
                                TaskMsg::LoaderPhase(text)
                            }
                        };
                        let _ = tx.send(msg);
                    };
                    let cancel = aicraft_core::cancel::CancelToken::new();
                    aicraft_core::loader::switch_loader(
                        &game_dir,
                        &instance,
                        &mc_version,
                        kind,
                        &version,
                        &mirror,
                        concurrency,
                        &cancel,
                        &send_progress,
                        &mut send,
                    )?;
                    Ok(())
                });
            }
            manage::Action::ChangeGameVersion(version) => {
                let Some(state) = self.manage.as_ref() else {
                    return;
                };
                let instance = state.version.clone();
                // 换完要按原加载器重装，镜像也就该按它挑：Fabric 与 Forge
                // 走的是两套下载源，拿错了会白白慢一截。
                let kind = state
                    .loader
                    .as_ref()
                    .map(|(kind, _)| *kind)
                    .unwrap_or(aicraft_core::loader::LoaderKind::Fabric);
                let game_dir = PathBuf::from(&self.game_dir);
                let mirror = self.loader_mirror(kind);
                let base_mirror = self.settings.mirror;
                let concurrency = self.settings.concurrency;
                let limit_kbps = self.settings.download_limit_kbps;
                // 新底座还没装过就先把它装上：候选列的是官方清单里的版本，
                // 没装过的那一版得先落盘，换底座才有东西可挂。
                let needs_base = !aicraft_core::install::is_installed(&game_dir, &version);
                self.manage_switch = Some((instance.clone(), format!("Minecraft {}", version)));
                self.download_bytes = None;
                self.download_progress = Some((0, 0, 0));
                self.loader_phase = None;
                self.speed_bps = 0.0;
                self.last_tick_at = None;
                self.last_tick_bytes = 0;
                // 进度面板上的「取消」要能真的停下来：令牌挂到窗口上。
                let cancel = aicraft_core::cancel::CancelToken::new();
                self.cancel_token = Some(cancel.clone());
                self.cancel_confirm = false;
                self.cancel_requested = false;
                self.install_created.clear();
                if needs_base {
                    self.install_created.push(version.clone());
                }
                self.spawn_task(format!("正在把 {} 换到 {}", instance, version), move |tx| {
                    let mut send = |line: &str| {
                        let _ = tx.send(TaskMsg::Log(line.to_string()));
                    };
                    let send_progress = |ev: aicraft_core::loader::LoaderProgress| {
                        let msg = match ev {
                            aicraft_core::loader::LoaderProgress::Tick { done, total, bytes } => {
                                TaskMsg::LoaderTick { done, total, bytes }
                            }
                            aicraft_core::loader::LoaderProgress::Working(text) => {
                                TaskMsg::LoaderPhase(text)
                            }
                        };
                        let _ = tx.send(msg);
                    };
                    if needs_base {
                        do_install(
                            &game_dir,
                            &version,
                            &version,
                            &base_mirror,
                            concurrency,
                            limit_kbps,
                            &cancel,
                            &tx,
                        )?;
                    }
                    aicraft_core::loader::change_game_version(
                        &game_dir,
                        &instance,
                        &version,
                        &mirror,
                        concurrency,
                        &cancel,
                        &send_progress,
                        &mut send,
                    )?;
                    Ok(())
                });
            }
            manage::Action::LoadUpgradeLoaderVersions { kind, game_version } => {
                self.start_fetch_upgrade_versions(kind, game_version);
            }
            manage::Action::Upgrade(ask) => {
                let ask = *ask;
                let game_dir = PathBuf::from(&self.game_dir);
                let base_mirror = self.settings.mirror;
                let concurrency = self.settings.concurrency;
                let limit_kbps = self.settings.download_limit_kbps;
                // 加载器用哪个镜像取决于它是什么：Fabric 与 Forge 是两套源。
                // 纯原版没加载器，就跟着全局设置走。
                let mirror = match ask.loader_kind {
                    Some(kind) => self.loader_mirror(kind),
                    None => base_mirror,
                };
                self.download_bytes = None;
                self.download_progress = Some((0, 0, 0));
                self.loader_phase = None;
                self.speed_bps = 0.0;
                self.last_tick_at = None;
                self.last_tick_bytes = 0;
                let cancel = aicraft_core::cancel::CancelToken::new();
                self.cancel_token = Some(cancel.clone());
                self.cancel_confirm = false;
                self.cancel_requested = false;
                self.install_created.clear();
                self.spawn_task(
                    format!("正在把 {} 升级到 {}", ask.instance, ask.to_game_version),
                    move |tx| {
                        let mut send = |line: &str| {
                            let _ = tx.send(TaskMsg::Log(line.to_string()));
                        };
                        let send_progress =
                            |ev: aicraft_core::upgrade::UpgradeProgress| {
                                let msg = match ev {
                                    aicraft_core::upgrade::UpgradeProgress::Stage(text)
                                    | aicraft_core::upgrade::UpgradeProgress::Working(text) => {
                                        TaskMsg::LoaderPhase(text)
                                    }
                                    aicraft_core::upgrade::UpgradeProgress::Tick {
                                        done,
                                        total,
                                        bytes,
                                    } => TaskMsg::LoaderTick { done, total, bytes },
                                    aicraft_core::upgrade::UpgradeProgress::Copy {
                                        done,
                                        total,
                                        bytes,
                                    } => TaskMsg::Progress { done, total, bytes },
                                };
                                let _ = tx.send(msg);
                            };
                        let request = aicraft_core::upgrade::UpgradeRequest {
                            game_dir: &game_dir,
                            instance: &ask.instance,
                            to_game_version: &ask.to_game_version,
                            target_instance: None,
                            loader_kind: ask.loader_kind,
                            loader_version: ask.loader_version.as_deref(),
                            mirror,
                            picks: Some(&ask.picks),
                            vanilla_only: ask.vanilla_only,
                        };
                        let plan = aicraft_core::upgrade::plan(&request, &mut send)?;
                        // 计划阶段攒下的提醒（比如「有几个停用的模组不会迁移」）
                        // 得先说出来：等执行完再提，玩家已经以为一切都带过去了。
                        for line in &plan.warnings {
                            send(line);
                        }
                        let config = aicraft_core::upgrade::RunConfig {
                            concurrency,
                            limit_kbps,
                            cancel: &cancel,
                        };
                        let report = aicraft_core::upgrade::execute(
                            &plan,
                            &config,
                            &send_progress,
                            &mut send,
                        )?;
                        let _ = tx.send(TaskMsg::Upgraded(Ok(report)));
                        Ok(())
                    },
                );
            }
        }
    }

    /// 删除版本的确认弹窗。
    ///
    /// 破坏性动作一律再问一次：删除删的是 `versions/<版本>/` 这一整层，
    /// 隔离实例的存档就在里面，没有回收站可退。
    /// 删账号前的确认。
    ///
    /// 账号删掉之后要重新登录才能回来（正版/第三方还得再走一遍浏览器或
    /// 密码），所以这里不学「点了就删」那种利落——多问一句，比让玩家
    /// 在日志里翻「我刚才是不是手滑了」划算。
    fn account_remove_modal(&mut self, ctx: &egui::Context, busy: bool) {
        let Some((uuid, name)) = self.pending_account_remove.clone() else {
            return;
        };
        let is_current = self.account.as_ref().map(|a| a.uuid.as_str()) == Some(uuid.as_str());
        let lines: &[&str] = if is_current {
            &["此为当前账号。移除后启动器将回到「未配置」状态，登录凭证一并删除，需重新登录方可再次使用。"]
        } else {
            &["登录凭证将一并删除。如需再次使用，请重新登录。"]
        };
        let ask = theme::Confirm {
            id: "aicraft-remove-account",
            title: "从列表中移除此账号？",
            subject: Some(&name),
            lines,
            danger: true,
            warn: true,
            confirm: "删除",
            width: 380.0,
        };
        match theme::confirm_dialog(ctx, busy, ask) {
            theme::Answer::Confirmed => {
                aicraft_core::audit::action(format!("账户：确认删除 {}", name));
                self.remove_account(&uuid);
                self.third_error = None;
                self.pending_account_remove = None;
            }
            theme::Answer::Dismissed => self.pending_account_remove = None,
            theme::Answer::Pending => {}
        }
    }

    fn delete_confirm_modal(&mut self, ctx: &egui::Context, busy: bool) {
        let Some(name) = self.pending_remove.clone() else {
            return;
        };
        let isolated = self.launch_isolation(&name);
        // 隔离实例一删就带走了存档，说明文字要转警示色；非隔离只是抹掉
        // versions/ 下那一层目录，语气可以放平 —— 红字吓人，别滥用。
        let lines: &[&str] = if isolated {
            &["存档、模组与配置均位于 versions/ 中，将一并删除，且无法恢复。"]
        } else {
            &["仅删除 versions/ 下的这一层目录，共用目录中的存档与模组不受影响。"]
        };
        let ask = theme::Confirm {
            id: "aicraft-delete-version",
            title: "删除此版本？",
            subject: Some(&name),
            lines,
            danger: true,
            warn: isolated,
            confirm: "确认删除",
            width: 380.0,
        };
        match theme::confirm_dialog(ctx, busy, ask) {
            theme::Answer::Confirmed => {
                aicraft_core::audit::action(format!("版本列表：确认删除 {}", name));
                self.delete_version(name);
                self.pending_remove = None;
            }
            theme::Answer::Dismissed => self.pending_remove = None,
            theme::Answer::Pending => {}
        }
    }

    /// 「恢复默认设置」的二次确认。
    ///
    /// 这一步不能省：恢复默认会一次抹掉下载源、并发、限速、内存、JVM 参数、
    /// 界面偏好 —— 玩家可能是误点了标题旁边那个小图标，代价却是一整套配置。
    fn reset_confirm_modal(&mut self, ctx: &egui::Context, busy: bool) {
        if !self.reset_confirm {
            return;
        }
        let lines: &[&str] = &[
            "下载源、并发、限速、内存、JVM 参数和界面偏好都会回到出厂状态。",
            "游戏目录、账号和已安装的版本不受影响。",
        ];
        let ask = theme::Confirm {
            id: "aicraft-reset-settings",
            title: "恢复默认设置？",
            subject: None,
            lines,
            danger: false,
            warn: false,
            confirm: "恢复默认",
            width: 380.0,
        };
        match theme::confirm_dialog(ctx, busy, ask) {
            theme::Answer::Confirmed => {
                aicraft_core::audit::action("设置：恢复默认设置");
                // 背景图是唯一一份落在数据目录里的「偏好」，恢复默认时也要清掉，
                // 不然文件还在，下次打开图又冒出来。
                let wallpaper = aicraft_core::settings::background_path();
                if let Err(e) = std::fs::remove_file(&wallpaper)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    logging::warn(format!("删背景图失败：{}", e));
                }
                self.wallpaper_note = None;
                self.settings = Settings::default();
                theme::set_alphas(self.settings.ui_alphas);
                // 恢复默认也算「拨了一下开关」：原来透明的话，这一下该从左往右填回去。
                self.wipe.begin(ctx, self.settings.transparent_titlebar);
                theme::set_animations(self.settings.animate_ui);
                logging::info("已恢复默认设置");
                self.reset_confirm = false;
            }
            theme::Answer::Dismissed => self.reset_confirm = false,
            theme::Answer::Pending => {}
        }
    }

    /// 校验完发现缺失时的询问：要不要现在补全。
    fn repair_confirm_modal(&mut self, ctx: &egui::Context, busy: bool) {
        let Some((name, problems)) = self.verify_prompt.clone() else {
            return;
        };
        let detail = format!("{} 中有 {} 个文件缺失或已损坏。", name, problems);
        let lines: &[&str] = &[&detail, "是否立即重新下载？详细信息已记录在日志中。"];
        let ask = theme::Confirm {
            id: "aicraft-repair-version",
            title: "检测到缺失的文件",
            subject: None,
            lines,
            danger: false,
            warn: false,
            confirm: "补全",
            width: 380.0,
        };
        match theme::confirm_dialog(ctx, busy, ask) {
            theme::Answer::Confirmed => {
                aicraft_core::audit::action(format!(
                    "校验：确认补全 {} 的 {} 处缺失",
                    name, problems
                ));
                self.verify_prompt = None;
                // 补全按名字走，顺手把选中项挪过去：玩家回列表时看到的
                // 应该就是他刚补的那个版本。
                if let Some(i) = self.versions.iter().position(|v| v.name == name) {
                    self.selected = Some(i);
                }
                self.start_repair(&name);
            }
            theme::Answer::Dismissed => self.verify_prompt = None,
            theme::Answer::Pending => {}
        }
    }

    /// 落点上已经有同名文件时问一句：换掉，还是算了。
    ///
    /// 不弹这个框的话，下载器会把「文件已经在、校验也对」当成成功直接跳过，
    /// 界面上什么都不发生 —— 玩家会以为按钮坏了。
    fn replace_confirm_modal(&mut self, ctx: &egui::Context, busy: bool) {
        let Some(ask) = self.pending_replace.as_ref() else {
            return;
        };
        let folder = ask
            .dest
            .parent()
            .map(|dir| dir.display().to_string())
            .unwrap_or_default();
        let existing = ask.existing.clone();
        let detail = format!("它会替换掉 {} 里那一份。", folder);
        let lines: &[&str] = &[
            &detail,
            "替换会重新下载一遍，把盘上那份覆盖掉；存档和设置不受影响。",
        ];
        let ask = theme::Confirm {
            id: "aicraft-replace-file",
            title: "这个文件已经装过了",
            subject: Some(&existing),
            lines,
            danger: false,
            warn: false,
            confirm: "替换",
            width: 400.0,
        };
        match theme::confirm_dialog(ctx, busy, ask) {
            theme::Answer::Confirmed => {
                let Some(ask) = self.pending_replace.take() else {
                    return;
                };
                aicraft_core::audit::action(format!("资源下载：替换 {}", ask.existing));
                self.push_download(ask.want.replacing_file(&ask.old_path));
            }
            theme::Answer::Dismissed => self.pending_replace = None,
            theme::Answer::Pending => {}
        }
    }

    /// 下载时贴在窗口底部的进度条：进度、速度、取消。
    ///
    /// 用 `Area` 而不是 `Modal`：它要浮在正文之上、贴着底边，
    /// 同时不挡住上面正在看的东西，也不吃背景点击。
    /// 启动时那张「节点进度」弹窗，连同糊掉的整屏。
    ///
    /// 顺序是有讲究的：先让后台把这一帧的画面抓下来（此时弹窗还没画过，
    /// 抓到的就是干净的首页），下一帧再铺糊图、摆弹窗。抓图没回来之前
    /// 什么都不画——宁可慢半帧，也不要把弹窗自己磨进去。
    fn launch_modal(&mut self, ctx: &egui::Context) {
        let Some(view) = self.launch_view.as_mut() else {
            return;
        };
        view.veil.request(ctx);
        if !view.veil.ready() {
            return;
        }
        let instance = view.instance.clone();
        let cancelling = view.cancelling;
        let warning = self.launch_warning.clone();
        let (step, total, label) = self
            .launch_phase
            .clone()
            .unwrap_or((1, LAUNCH_STEPS, "准备中…".to_string()));
        // 游标每帧朝目标挪一点：后台报的是整数步，画面上滑过去才不跳。
        let progress = view.advance(step, total, ctx);
        let animate = self.settings.animate_ui;
        // 弹出和启动失败那张同一个节奏：卡片从中间长开，糊底留在原处。
        // 计时从这里起：糊底没回来之前上面已经 return 了，早就算等于白播。
        // 已演完的弹窗会说「不用管」，那就按原尺寸画（1.0 = 不缩放）。
        let pop = theme::dialog_pop(&mut view.pop_at, animate, ctx).unwrap_or(1.0);

        view.veil.paint(ctx);
        let clicked = launchview::show(
            ctx,
            launchview::View {
                instance: &instance,
                step,
                total,
                label: &label,
                cancelling,
                warning: warning.as_deref(),
                progress,
            },
            pop,
        );
        if clicked {
            aicraft_core::audit::action("启动弹窗：取消启动");
            if let Some(view) = self.launch_view.as_mut() {
                view.cancel();
            }
        }
    }

    /// 每帧推一把队列：收线程回来的话、按上限放新的出去。
    ///
    /// 放在 `logic` 里而不是画界面的那一帧：`pump` 会起线程，而绘制里
    /// 起线程会让这一帧的布局和下一帧对不上（刚起的那份还没排到行里）。
    fn pump_downloads(&mut self) {
        let game_dir = PathBuf::from(&self.game_dir);
        let staging = aicraft_core::settings::data_dir().join("downloads");
        self.downloads.pump(&game_dir, &staging);
    }

    /// 收队列里各条线程的回话。
    fn poll_downloads(&mut self) {
        let lines = self.downloads.poll();
        let mut installed = false;
        for (line, ok) in lines {
            if ok {
                logging::info(line);
                installed = true;
            } else {
                logging::warn(line);
            }
        }
        // 装进实例的东西要马上在「管理」页看得见，否则玩家下完切过去
        // 还是一片旧列表，以为没装上。
        if installed
            && let Some(state) = self.manage.as_mut()
        {
            state.reload(Path::new(&self.game_dir));
        }
        // 下好的整合包交给导入流程。导入要玩家确认实例名，所以一次只交一份；
        // `take_pack_file` 见到全局 `busy` 会拒收，那就留着下一帧再交。
        if self.busy.is_none()
            && !self.pack.busy()
            && let Some(path) = self.downloads.take_next_pack()
        {
            self.take_pack_file(path);
        }
    }

    /// 下载队列那张卡片：几个文件一起下的时候，一行一份，摊在屏幕底部。
    ///
    /// 和 [`App::progress_panel`] 分工：那条跟的是「装游戏 / 装加载器」这一整件事，
    /// 一次只能有一件；这里跟的是资源下载，几份文件各自跑各自的线程。
    /// 两者同时出现时队列排在下面，互不遮挡。
    ///
    /// 收起之后只剩左下角一枚小胶囊，一行「箭头 + 百分比」——
    /// 玩家想接着逛页面时，这块不该一直占着视线；完整信息在悬停提示里。
    fn downloads_panel(&mut self, ctx: &egui::Context) {
        if self.downloads.is_empty() || self.launch_view.is_some() {
            return;
        }
        let collapsed = self.downloads.collapsed;
        // 不透明白底，不走 `card_fill()`：那张卡片后面常常压着壁纸和按钮，
        // 半透明时底下的字会从行缝里透出来，和队列里的文件名叠成两层。
        // 磨砂那一套是给「启动 / 装游戏」那种整屏遮罩用的，这里不需要。
        let fill = theme::CARD;
        let mut cancel_id: Option<u64> = None;
        let mut clear_clicked = false;
        let mut toggle_clicked = false;

        if collapsed {
            // 收起之后只剩左下角一枚小胶囊，宽度稳稳压在侧边栏以内。
            //
            // 以前是横着一行「1 个下载中 · 8% 35.6 KB/s」，字一多就比侧边栏还宽，
            // 从导航栏底下探出去一截，看着像贴错了地方。拆成两行之后还是不放心 ——
            // 速度那一行再长也是白占地方。现在只留**一行**：箭头加百分比，
            // 有多个文件时前面挂个数量。速度、文件数这些细节全放进悬停提示，
            // 想看清楚就把鼠标停上去，或者点一下把卡片重新摊开。
            //
            // 这样最长的文案是「已完成」（三字）和「2 · 100%」，离 `NAV_WIDTH`
            // 还留着大半截余量，换字号、换语言都不会再探出去。
            let active = self.downloads.active();
            let frac = self.downloads.overall_frac();
            let speed = self.downloads.overall_speed();
            let head = if active > 0 {
                match frac {
                    Some(frac) if active > 1 => format!("{active} · {:.0}%", frac * 100.0),
                    Some(frac) => format!("{:.0}%", frac * 100.0),
                    None => format!("{active} 个"),
                }
            } else {
                "已完成".to_string()
            };
            let tip = if active > 0 {
                let speed = if speed >= 1.0 {
                    format!("{}/s", human_size(speed))
                } else {
                    "速度待测".to_string()
                };
                match frac {
                    Some(frac) => {
                        format!("{active} 个下载中 · {:.0}% · {speed}，点击展开", frac * 100.0)
                    }
                    None => format!("{active} 个下载中 · {speed}，点击展开"),
                }
            } else {
                format!("{} 个已完成，点击展开", self.downloads.finished())
            };
            egui::Area::new(egui::Id::unique("aicraft-downloads-pill"))
                .anchor(egui::Align2::LEFT_BOTTOM, egui::vec2(16.0, -16.0))
                .order(egui::Order::Foreground)
                .show(ctx, |ui| {
                    let frame = egui::Frame::NONE
                        .fill(fill)
                        .stroke(egui::Stroke::new(1.0, theme::BORDER))
                        .corner_radius(theme::RADIUS_CARD)
                        .inner_margin(egui::Margin::symmetric(9, 6))
                        .shadow(egui::Shadow {
                            offset: [0, 4],
                            blur: 16,
                            spread: 0,
                            color: egui::Color32::from_black_alpha(26),
                        })
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(4.0, 0.0);
                            ui.horizontal(|ui| {
                                // 箭头指向上方：点一下把卡片重新摊开。
                                let (rect, response) = ui.allocate_exact_size(
                                    egui::vec2(13.0, 13.0),
                                    egui::Sense::click(),
                                );
                                theme::chevron_glyph(
                                    ui.painter(),
                                    rect.center(),
                                    1.0,
                                    theme::hover_fill(
                                        theme::TEXT_WEAK,
                                        theme::accent_strong(),
                                        theme::hover_t(
                                            ui.ctx(),
                                            response.id.with("hover"),
                                            response.hovered(),
                                        ),
                                    ),
                                );
                                if theme::hand(response).clicked() {
                                    toggle_clicked = true;
                                }
                                ui.label(
                                    egui::RichText::new(head)
                                        .size(12.0)
                                        .color(theme::TEXT_WEAK),
                                );
                            });
                        });
                    frame.response.on_hover_text(tip);
                });
            if toggle_clicked {
                self.downloads.collapsed = false;
            }
            return;
        }

        let (rows, rest) = self.downloads.views(queue::VISIBLE_ROWS);
        let active = self.downloads.active();
        let finished = self.downloads.finished();
        let speed = self.downloads.overall_speed();
        let waiting = self.downloads.waiting();
        let head = if active > 0 {
            if waiting > 0 {
                format!("正在下载 {} 个文件 · {} 个排队", active, waiting)
            } else {
                format!("正在下载 {} 个文件", active)
            }
        } else {
            "下载完成".to_string()
        };

        egui::Area::new(egui::Id::unique("aicraft-downloads-panel"))
            .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -16.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(fill)
                    .stroke(egui::Stroke::new(1.0, theme::BORDER))
                    .corner_radius(12.0)
                    .inner_margin(egui::Margin::symmetric(14, 12))
                    .shadow(egui::Shadow {
                        offset: [0, 4],
                        blur: 16,
                        spread: 0,
                        color: egui::Color32::from_black_alpha(26),
                    })
                    .show(ui, |ui| {
                        ui.set_width(560.0);
                        ui.horizontal(|ui| {
                            // 左侧那枚箭头：点一下把卡片收成小胶囊。
                            let (rect, response) = ui.allocate_exact_size(
                                egui::vec2(18.0, 18.0),
                                egui::Sense::click(),
                            );
                            theme::chevron_glyph(
                                ui.painter(),
                                rect.center(),
                                0.0,
                                theme::hover_fill(
                                    theme::TEXT_FAINT,
                                    theme::accent_strong(),
                                    theme::hover_t(
                                        ui.ctx(),
                                        response.id.with("hover"),
                                        response.hovered(),
                                    ),
                                ),
                            );
                            if theme::hand(response).clicked()
                            {
                                toggle_clicked = true;
                            }
                            ui.label(
                                egui::RichText::new(head)
                                    .size(12.5)
                                    .color(theme::TEXT_WEAK),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if finished > 0
                                        && theme::small_ghost_button(
                                            ui,
                                            "清除已完成",
                                            true,
                                            84.0,
                                        )
                                        .clicked()
                                    {
                                        clear_clicked = true;
                                    }
                                    if speed >= 1.0 {
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "{}/s",
                                                human_size(speed)
                                            ))
                                            .size(12.0)
                                            .color(theme::accent_strong()),
                                        );
                                    }
                                },
                            );
                        });
                        ui.add_space(6.0);

                        for row in &rows {
                            let hit = download_row(ui, row);
                            if hit {
                                cancel_id = Some(row.id);
                            }
                        }
                        if rest > 0 {
                            ui.label(
                                egui::RichText::new(format!("还有 {} 个未列出", rest))
                                    .size(11.5)
                                    .color(theme::TEXT_FAINT),
                            );
                        }
                    });
            });

        if toggle_clicked {
            self.downloads.collapsed = true;
        }
        if clear_clicked {
            self.downloads.clear_finished();
        }
        if let Some(id) = cancel_id {
            aicraft_core::audit::action("下载队列：取消一个下载");
            self.downloads.cancel(id);
        }
    }

    fn progress_panel(&mut self, ctx: &egui::Context) {
        // 三种形态都画这张卡片：
        // - 有 `download_progress`：下载，能算出百分比，走普通进度条；
        // - 有 `launch_phase`：启动游戏那几步（读清单 / 挑 Java / 拼参数 /
        //   解压 natives / 起进程），步骤数是固定的，也走百分比；
        // - 只有 `loader_phase`：跑 java 安装器那种说不清进度的阶段，
        //   换成来回滚动的动画条，绝不假装知道进度。
        let Some(busy) = self.busy.clone() else {
            return;
        };
        // 启动的进度归弹窗管（launchview）：整屏已经糊了，底下再浮一条
        // 卡片只会多出一块没人看的东西。
        if self.launch_view.is_some() {
            return;
        }
        if self.download_progress.is_none()
            && self.loader_phase.is_none()
            && self.launch_phase.is_none()
        {
            return;
        }
        let phase = self.loader_phase.clone();
        let launching = self.launch_phase.clone();
        let (done, total, bytes) = self.download_progress.unwrap_or((0, 0, 0));
        let bytes_total = self.download_bytes.filter(|goal| *goal > 0);

        // 启动阶段和下载阶段都算得出比例，只是刻度不同。
        let frac = if let Some((step, steps, _)) = &launching {
            if *steps > 0 {
                *step as f32 / *steps as f32
            } else {
                0.0
            }
        } else if total > 0 {
            done as f32 / total as f32
        } else {
            byte_frac(bytes, bytes_total).unwrap_or(0.0)
        };
        let speed_text = if self.speed_bps >= 1.0 {
            format!("{}/s", human_size(self.speed_bps))
        } else {
            String::new()
        };
        let confirm = self.cancel_confirm;
        let requested = self.cancel_requested;

        let mut cancel_clicked = false;
        let mut confirm_clicked = false;
        let mut resume_clicked = false;

        // 卡片背后那层磨砂：整屏先糊一张底，只铺在卡片那一块。
        //
        // 截图得赶在卡片画出来之前叫，否则糊底里会留下卡片自己的影子 ——
        // 所以第一帧先让位，下一帧连底带卡片一起出来。截图一直不回来时
        // `ready()` 会在 350 毫秒后放行，退化成不透明白，卡片照样能看。
        if !self.frost.is_asked() {
            self.frost.reset();
            self.frost.want_frost = true;
            self.frost.request(ctx);
            return;
        }
        if !self.frost.ready() {
            return;
        }
        let frosted = self.frost.has_frost();
        let fill = if frosted {
            theme::glass_fill()
        } else {
            theme::card_fill()
        };

        let panel = egui::Area::new(egui::Id::unique("aicraft-progress-panel"))
            .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -16.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(fill)
                    .stroke(egui::Stroke::new(1.0, theme::BORDER))
                    .corner_radius(12.0)
                    .inner_margin(egui::Margin::symmetric(14, 12))
                    .shadow(egui::Shadow {
                        offset: [0, 4],
                        blur: 16,
                        spread: 0,
                        color: egui::Color32::from_black_alpha(26),
                    })
                    .show(ui, |ui| {
                        ui.set_width(540.0);

                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new(busy.clone())
                                    .size(12.5)
                                    .color(theme::TEXT_WEAK),
                            );
                            if !speed_text.is_empty() {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            egui::RichText::new(speed_text.clone())
                                                .size(12.0)
                                                .color(theme::accent_strong()),
                                        );
                                    },
                                );
                            }
                        });
                        if let Some(phase) = &phase {
                            ui.add_space(2.0);
                            ui.label(
                                egui::RichText::new(phase.clone())
                                    .size(11.5)
                                    .color(theme::TEXT_WEAK),
                            );
                        }
                        if let Some((step, steps, label)) = &launching {
                            ui.add_space(2.0);
                            ui.label(
                                egui::RichText::new(format!(
                                    "第 {} / {} 步：{}",
                                    step, steps, label
                                ))
                                .size(11.5)
                                .color(theme::TEXT_WEAK),
                            );
                        }
                        ui.add_space(6.0);

                        if phase.is_some() {
                            // 说明文字不往条里塞：ProgressBar 的文字是画在条中间的，
                            // 长句子会把条撑成半透明色块、还会被裁掉一截，
                            // 已经在上面的标题行说清了，这里只留一条干净的动画。
                            indeterminate_bar(ui, 18.0);
                        } else if launching.is_some() {
                            // 启动这几步没有文件计数，条里只写百分比。
                            ui.add(
                                egui::ProgressBar::new(frac)
                                    .desired_width(ui.available_width())
                                    .text(format!("{:.0}%", frac * 100.0)),
                            );
                        } else if let Some(goal) = bytes_total {
                            // 单个文件：刻度是字节，条里写「已下 / 总量」。
                            ui.add(
                                egui::ProgressBar::new(frac)
                                    .desired_width(ui.available_width())
                                    .text(format!(
                                        "{} / {}（{:.0}%）",
                                        human_size(bytes as f64),
                                        human_size(goal as f64),
                                        frac * 100.0
                                    )),
                            );
                        } else if total == 0 {
                            // 老条目没给 size：能报已下载多少，但比例真的不知道。
                            indeterminate_bar(ui, 18.0);
                        } else {
                            ui.add(
                                egui::ProgressBar::new(frac)
                                    .desired_width(ui.available_width())
                                    .text(format!("{} / {}（{:.0}%）", done, total, frac * 100.0)),
                            );
                        }
                        ui.add_space(8.0);

                        // 启动这几步没有下载量，也没法中途叫停（进程还没起来，
                        // 取消要么装没发生、要么留下半截 dll），所以不摆按钮。
                        if launching.is_some() {
                            ui.label(
                                egui::RichText::new("游戏窗口出现后这里会自动收起。")
                                    .size(12.0)
                                    .color(theme::TEXT_WEAK),
                            );
                        } else if confirm {
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new("取消后，本次已下载的文件将被删除。")
                                        .size(12.0)
                                        .color(theme::DANGER),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .button(
                                                egui::RichText::new("确定取消")
                                                    .color(theme::DANGER),
                                            )
                                            .clicked()
                                        {
                                            confirm_clicked = true;
                                        }
                                        if ui.button("继续下载").clicked() {
                                            resume_clicked = true;
                                        }
                                    },
                                );
                            });
                        } else {
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(if phase.is_some() {
                                        "此步骤没有百分比进度".to_string()
                                    } else if let Some(goal) = bytes_total {
                                        format!(
                                            "已下载 {} / {}",
                                            human_size(bytes as f64),
                                            human_size(goal as f64)
                                        )
                                    } else {
                                        format!("已下载 {}", human_size(bytes as f64))
                                    })
                                    .size(12.0)
                                    .color(theme::TEXT_WEAK),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let label = if requested {
                                            "正在停止…"
                                        } else {
                                            "取消下载"
                                        };
                                        if ui
                                            .add_enabled(
                                                !requested,
                                                egui::Button::new(label)
                                                    .min_size(egui::vec2(78.0, 24.0)),
                                            )
                                            .clicked()
                                        {
                                            cancel_clicked = true;
                                        }
                                    },
                                );
                            });
                        }
                    });
            });

        // 糊底画在卡片下面：`paint_in` 是 `Order::Middle`，卡片是 `Foreground`，
        // 谁先调都不影响上下关系。
        if frosted {
            self.frost.paint_in(ctx, panel.response.rect, 12, 1.0);
        }

        if cancel_clicked {
            aicraft_core::audit::action("下载：点了取消（等确认）");
            self.cancel_confirm = true;
        }
        if resume_clicked {
            aicraft_core::audit::action("下载：继续下载");
            self.cancel_confirm = false;
        }
        if confirm_clicked {
            aicraft_core::audit::action("下载：确认取消");
            self.cancel_confirm = false;
            self.cancel_requested = true;
            if let Some(token) = &self.cancel_token {
                token.cancel();
            }
            logging::info("取消下载：正在让下载器停下来…");
        }
    }

    /// 轮询后台消息。`now` 是 egui 时间（秒），用来算下载速度与停留计时。
    fn poll(&mut self, now: f64) {
        let Some(rx) = &self.rx else { return };
        let mut logs = Vec::new();
        let mut finished = false;
        let mut installed = false;
        // `rx` 借用着 `self`，所以「删文件」不能写在循环里，先记个旗标。
        let mut cancel_cleanup = false;

        while let Ok(msg) = rx.try_recv() {
            match msg {
                TaskMsg::Log(line) => logs.push((line, Level::Info)),
                TaskMsg::LoaderVersions {
                    game_version,
                    kind,
                    list,
                } => {
                    if let Some(state) = self.manage.as_mut()
                        && state.loader_open == Some(kind) {
                        state.set_loader_versions(kind, game_version.clone(), list.clone());
                    }
                    if let Some(wizard) = self.wizard.as_mut() {
                        wizard.set_versions(game_version, kind, list);
                    }
                }
                TaskMsg::LoaderFailed(message) => {
                    if let Some(state) = self.manage.as_mut() {
                        state.fail_loader_versions(message.clone());
                    }
                    if let Some(wizard) = self.wizard.as_mut() {
                        wizard.fail_loading(message);
                    }
                }
                TaskMsg::Upgraded(result) => {
                    match result {
                        Ok(report) => {
                            if report.cancelled {
                                logs.push(("升级已取消".to_string(), Level::Warn));
                            } else {
                                logs.push((
                                    format!(
                                        "新实例 {} 已创建：Minecraft {}，迁移 {} 个文件，更新 {} 个模组",
                                        report.instance,
                                        report.game_version,
                                        report.copied,
                                        report.mods_updated
                                    ),
                                    Level::Info,
                                ));
                                self.upgrade_done = Some(report);
                                installed = true;
                            }
                        }
                        Err(e) => logs.push((format!("升级失败：{}", e), Level::Error)),
                    }
                }
                // 游戏进程起来之后，启动器按设置决定自己退不退出。
                // 这个分支只记旗标：真正关窗口得在 ui() 里发 ViewportCommand。
                TaskMsg::GameRunning(pid) => {
                    self.launch_phase =
                        Some((LAUNCH_STEPS, LAUNCH_STEPS, "等待游戏窗口出现…".to_string()));
                    // 记下 pid：「等窗口」回来的时候要拿它安排重开。
                    self.launching_pid = Some(pid);
                }
                TaskMsg::GameWindow { pid, shown } => {
                    // 窗口出来了（或者等超了），面板到此为止。
                    // 留着它会一直停在最后一步，好像还卡在那里。
                    // 但 busy 不动：还在等游戏退出，不能让人再点一次启动。
                    self.launch_phase = None;
                    self.launch_warning = None;
                    self.launching_pid = None;
                    // 弹窗和糊底一起收掉：窗口都出来了，再盖着就只是碍事。
                    self.launch_view = None;
                    let mode = self.settings.launcher_mode;
                    if shown && mode != aicraft_core::LauncherMode::KeepOpen {
                        if mode == aicraft_core::LauncherMode::Reopen {
                            spawn_reopen_watcher(pid);
                        }
                        self.close_after_launch = true;
                    }
                }
                TaskMsg::LaunchIssue(issue) => {
                    self.launch_issue = Some(issue);
                    // 上一张弹窗复制过，不代表这一张也复制过。
                    self.launch_issue_copied = false;
                    // 新一轮失败是另一张弹窗，值得再弹一次：把「演完了」
                    // 抹回「还没开始」，动画从这一帧重新计时。
                    self.issue_pop_at = None;
                }
                TaskMsg::Verified { version, problems } => {
                    apply_verified(&mut self.verify_prompt, self.manage.as_mut(), &version, problems);
                }
                TaskMsg::Installed => {
                    installed = true;
                    // 装完立刻按全局开关把实例目录建出来。这一笔落盘之后
                    // `detect_mode` 才认它是隔离实例，管理页和模组目录才会
                    // 落到 `versions/<id>/` 下面 —— 以前只在启动那一刻才建，
                    // 新装的版本在管理页里一直算「共享」，模组全进了根目录。
                    let game_dir = PathBuf::from(&self.game_dir);
                    let names = install_targets(
                        &self.install_created,
                        self.version_mgr.installing.as_ref(),
                    );
                    for name in &names {
                        isolate_on_install(&game_dir, name, self.settings.isolate_instances);
                    }
                    // 名字要在 `install_created` 里留住：带加载器的安装会连发
                    // 两次 Installed（原版一次、加载器一次），第一次就把
                    // `installing` 收掉的话，第二次只剩一个名字能认。
                    for name in names {
                        if !self.install_created.iter().any(|have| have == &name) {
                            self.install_created.push(name);
                        }
                    }
                    self.version_mgr.installing = None;
                }
                TaskMsg::Exported(result) => {
                    if let Some(state) = self.manage.as_mut() {
                        state.exporting = None;
                        state.export_notice = Some(match &result {
                            Ok(report) if report.cancelled => ("导出已取消".to_string(), false),
                            Ok(report) => (
                                format!(
                                    "导出完成：{} 个文件，{}",
                                    report.files,
                                    human_size(report.bytes as f64)
                                ),
                                true,
                            ),
                            Err(e) => (format!("导出失败：{}", e), false),
                        });
                    }
                    if let Ok(report) = result
                        && !report.cancelled {
                        let _ = aicraft_core::spawn::silent(aicraft_core::sysbin::windows_exe("explorer"))
                            .arg(format!("/select,{}", report.path.display()))
                            .spawn();
                        logging::info(format!(
                            "整合包已导出到 {}（{} 个文件，{}）",
                            report.path.display(),
                            report.files,
                            human_size(report.bytes as f64)
                        ));
                        for line in &report.warnings {
                            logging::warn(line.clone());
                        }
                    }
                }
                TaskMsg::ModScanProgress { generation, event } => {
                    self.update_tasks.on_scan_progress(generation, &event);
                }
                TaskMsg::ModUpdateFile {
                    generation,
                    index,
                    filename,
                    total_bytes,
                } => {
                    self.update_tasks
                        .on_update_file(generation, index, &filename, total_bytes);
                }
                TaskMsg::ModUpdateBytes { generation, bytes } => {
                    self.update_tasks.on_update_bytes(generation, bytes, now);
                }
                TaskMsg::ModUpdateDone { generation, index, ok } => {
                    self.update_tasks.on_update_done(generation, index, ok);
                }
                TaskMsg::ModUpdates { generation, list } => {
                    // 只有「当前这一轮、没被取消」的结果才写进 updates；
                    // 取消后迟到的半截/整份结果一律不认。
                    if self.update_tasks.accept_updates(generation)
                        && let Some(state) = self.manage.as_mut()
                    {
                        state.set_updates(list);
                        // AICRAFT_UPDATE_PICK=1：检查完直接把「全部更新」那张表摊开，
                        // 截图用。真点一次留给人自己做。
                        if std::env::var("AICRAFT_UPDATE_PICK").is_ok()
                            && !state.updates.is_empty()
                        {
                            state.update_pick =
                                Some(state.updates.iter().map(|c| c.path.clone()).collect());
                        }
                    }
                }
                TaskMsg::ModUpdated { generation, done, failed } => {
                    if self.update_tasks.accept_updated(generation)
                        && let Some(state) = self.manage.as_mut()
                    {
                        state.update_busy = None;
                        state.update_notice = Some(if failed.is_empty() {
                            (format!("更新了 {} 个模组", done), true)
                        } else {
                            (
                                format!("已更新 {} 个，{} 个失败（详见日志）", done, failed.len()),
                                false,
                            )
                        });
                        state.updates.clear();
                        state.reload(Path::new(&self.game_dir));
                    }
                    for line in failed {
                        logging::warn(line);
                    }
                }
                // 模组下载的结束消息走 `mod_download_rx`（一次一个文件的独立通道），
                // 不会出现在全局 `rx` 里；这里只是让匹配保持穷尽。
                TaskMsg::ModDownloadDone { .. } => {}
                TaskMsg::Account(account) => {
                    // 正版登录成功：账号文件已经被 finish_login 写好，
                    // 这里重新读一遍是为了让左栏列表立刻多出这一条。
                    self.accounts = AccountStore::load_or_default(&store::default_path());
                    self.username = account.username.clone();
                    self.account = Some(account);
                }
                TaskMsg::ThirdParty(result) => match result {
                    Ok(session) => {
                        let stored = store::StoredAccount::from_yggdrasil(&session);
                        let path = store::default_path();
                        // 套一层文件锁再写：正开着另一个启动器时，
                        // 直接整体覆盖会把对方刚加进去的账号抹掉。
                        match store::update(&path, |saved| {
                            saved.upsert(stored.clone());
                            Ok(())
                        }) {
                            Ok(saved) => {
                                logging::info(format!(
                                    "已登录第三方账户 {}（{}）",
                                    stored.name, session.api_root
                                ));
                                // 缓存同步一份：左栏列表下一帧就要显示这条新账号
                                self.accounts = saved;
                            }
                            Err(e) => {
                                logging::warn(format!(
                                    "第三方账户登录成功，但保存账号失败：{}",
                                    e
                                ));
                            }
                        }
                        self.username = stored.name.clone();
                        // 这里不能调 `self.persist_settings_quietly()`：整份 `&mut self`
                        // 会和循环开头借出去的 `rx` 打架。字段各写各的就不会。
                        self.settings.clamp();
                        if let Err(e) = self.settings.save(&settings_path()) {
                            logging::warn(format!("保存设置失败: {}", e));
                        }
                        self.account = Some(stored.to_account());
                        self.third_pass.clear();
                        self.third_error = None;
                        // 与离线名字那条一样：登上了就留在原地，让下面那张
                        // 「现在挂着谁」的卡片直接告诉玩家结果。
                    }
                    Err(e) => {
                        logging::warn(format!("第三方登录失败：{}", e));
                        self.third_error = Some(e);
                        self.third_pass.clear();
                    }
                },
                TaskMsg::LoaderTick { done, total, bytes } => {
                    // 加载器这一段的计数是它自己的一批文件，和原版那 3xxx 个
                    // 不是一套刻度，所以直接整份替换，不做「只增不减」的保护。
                    self.download_progress = Some((done, total, bytes));
                    self.loader_phase = None;
                    let now = std::time::Instant::now();
                    if let (Some(at), sample) = (self.last_tick_at, self.last_tick_bytes) {
                        let secs = now.duration_since(at).as_secs_f64();
                        let delta = bytes.saturating_sub(sample);
                        if secs >= 0.25 && delta > 0 {
                            let instant = delta as f64 / secs;
                            self.speed_bps = if self.speed_bps > 0.0 {
                                self.speed_bps * 0.6 + instant * 0.4
                            } else {
                                instant
                            };
                            self.last_tick_at = Some(now);
                            self.last_tick_bytes = bytes;
                        }
                    } else {
                        self.last_tick_at = Some(now);
                        self.last_tick_bytes = bytes;
                    }
                }
                TaskMsg::LaunchWarning(text) => {
                    logging::warn(text.clone());
                    self.launch_warning = Some(text);
                }
                TaskMsg::LaunchPhase { step, total, label } => {
                    self.launch_phase = Some((step, total, label));
                    // 启动这几步都不是下载，别让「已下载 0 B」留在下面
                    self.download_progress = None;
                    self.loader_phase = None;
                    self.speed_bps = 0.0;
                }
                TaskMsg::LoaderPhase(text) => {
                    // 卡片上那份进度跟底部面板同源：同一句话，两个地方都要看得到。
                    if let Some(prompt) = self.java_prompt.as_mut()
                        && prompt.error.is_none() {
                        prompt.progress = Some(text.clone());
                    }
                    self.loader_phase = Some(text);
                    // 说不清进度的时候别留一个停在 97% 的条，清掉，
                    // 让面板显示滚动的动画条。
                    self.download_progress = None;
                    self.speed_bps = 0.0;
                }
                TaskMsg::Progress { done, total, bytes } => {
                    // `done` 事件只带字节数时为 0，不能让它覆盖已完成计数，
                    // 否则进度条会来回跳。
                    let prev_done = self.download_progress.map(|(d, _, _)| d).unwrap_or(0);
                    let prev_bytes = self.download_progress.map(|(_, _, b)| b).unwrap_or(0);
                    let new_done = if done > 0 { done } else { prev_done };
                    let new_bytes = bytes.max(prev_bytes);
                    self.download_progress = Some((new_done, total, new_bytes));

                    // 速度只能自己算：核心只报累计字节。取样间隔太短会让数字
                    // 抖得没法看，所以至少隔 0.25 秒才更新一次，并且做一点平滑。
                    let now = std::time::Instant::now();
                    if let (Some(at), sample) = (self.last_tick_at, self.last_tick_bytes) {
                        let secs = now.duration_since(at).as_secs_f64();
                        let delta = new_bytes.saturating_sub(sample);
                        if secs >= 0.25 && delta > 0 {
                            let instant = delta as f64 / secs;
                            self.speed_bps = if self.speed_bps > 0.0 {
                                self.speed_bps * 0.6 + instant * 0.4
                            } else {
                                instant
                            };
                            self.last_tick_at = Some(now);
                            self.last_tick_bytes = new_bytes;
                        }
                    } else {
                        self.last_tick_at = Some(now);
                        self.last_tick_bytes = new_bytes;
                    }
                }
                TaskMsg::JavaMissing { major } => {
                    // 记下来等启动失败后开弹窗。这里不立刻开：
                    // 紧接着还有 Finished(Err) 要写进日志，弹窗会遮住它。
                    self.java_prompt = Some(JavaPrompt {
                        major,
                        path: None,
                        actual: None,
                        progress: None,
                        error: None,
                    });
                    logs.push((
                        format!("本机缺少 Java {}：可由启动器下载安装", major),
                        Level::Warn,
                    ));
                }
                TaskMsg::JavaMismatch {
                    major,
                    path,
                    actual,
                } => {
                    // 设置里钉死的那份和这个版本对不上 —— 不替玩家改设置，
                    // 只问一句「确定要用它吗」。设置留在原处，下次还问。
                    let shown = match actual {
                        Some(actual) => format!("Java {}", actual),
                        None => "无法识别版本".to_string(),
                    };
                    logs.push((
                        format!(
                            "设置中指定的 Java 为 {}，此版本要求 Java {}：可在弹窗中直接安装",
                            shown, major
                        ),
                        Level::Warn,
                    ));
                    self.java_prompt = Some(JavaPrompt {
                        major,
                        path: Some(path),
                        actual,
                        progress: None,
                        error: None,
                    });
                }
                TaskMsg::JavaInstalled(result) => {
                    match result {
                        Ok(runtime) => {
                            logging::info(format!(
                                "Java {} 已安装：{}",
                                runtime.major_version,
                                runtime.path.display()
                            ));
                            self.java_prompt = None;
                            // 真正的「接着启动」放在 `finished` 之后：此刻
                            // `busy` 还是「正在安装 Java」，直接起新任务会把它盖掉。
                        }
                        Err(e) => {
                            logging::error(format!("安装 Java 失败：{}", e));
                            if let Some(prompt) = self.java_prompt.as_mut() {
                                prompt.progress = None;
                                prompt.error = Some(e);
                            }
                        }
                    }
                }
                TaskMsg::Finished(result) => {
                    if let Some((instance, what)) = self.manage_switch.take() {
                        let game_dir = PathBuf::from(&self.game_dir);
                        let ok = matches!(result, Ok(()));
                        if let Some(state) = self.manage.as_mut() {
                            state.refresh_identity(&game_dir);
                            state.loader_versions.clear();
                            state.loader_for = None;
                            state.reload(&game_dir);
                        }
                        if ok {
                            logging::info(format!("{} 现在用 {}", instance, what));
                            // 加载器换了，版本列表里那枚标签也得跟着变。
                            // 只改这一个字段，不用整盘重扫（重扫会清掉选中项）。
                            refresh_loader_tag(&mut self.versions, &game_dir, &instance);
                        }
                    }
                    if self.cancel_requested {
                        // 用户自己停的，不该报成失败。
                        logs.push(("已取消安装".to_string(), Level::Warn));
                        cancel_cleanup = true;
                    } else if matches!(&result, Err(e) if e == CANCELLED) {
                        // 启动被人按了停：不是故障，写一行就够。
                        logs.push((CANCELLED.to_string(), Level::Warn));
                    } else {
                        match result {
                            Ok(()) => logs.push(("完成".to_string(), Level::Info)),
                            Err(e) => logs.push((format!("失败: {}", e), Level::Error)),
                        }
                    }
                    finished = true;
                }
            }
        }

        for (line, level) in logs {
            logging::log(level, line);
        }
        if cancel_cleanup {
            self.drop_install_leftovers();
            installed = true;
        }
        // 刚把 Java 装好的话，接着把玩家原本想做的那件事做掉：
        // 他点那一下按钮本来就是为了进游戏，再让他按一次「启动」是多余的。
        let relaunch = if finished {
            self.java_retry.take().filter(|(instance, _)| {
                self.selected_version().map(|v| v.name.clone()) == Some(instance.clone())
            })
        } else {
            None
        };
        if relaunch.is_some() {
            aicraft_core::audit::action("缺 Java：安装完成，继续启动");
        }
        if finished {
            self.rx = None;
            self.busy = None;
            self.frost.reset();
            self.download_progress = None;
            self.download_bytes = None;
            self.cancel_token = None;
            self.cancel_confirm = false;
            self.cancel_requested = false;
            self.speed_bps = 0.0;
            self.last_tick_at = None;
            self.last_tick_bytes = 0;
            self.launch_phase = None;
            self.launch_warning = None;
            // 启动失败 / 被取消：弹窗也得走，不然它会一直挂在「第 2 步」。
            self.launch_view = None;
            // 装失败时把「正在安装 X」收回来。清单那边不归这里管：
            // 拉清单走自己的 `manifest_rx`，这条任务结束跟它没关系。
            self.version_mgr.installing = None;
            // 这一批已经落盘了，不再属于「这次创建、取消时要删的残余」。
            // 不清的话，之后随便哪次别的任务被取消（比如启动被按停），
            // 都会把上一次装好的版本目录一起删掉。
            self.install_created.clear();
        }
        // 装完立刻刷新本地列表，让新版本马上可选
        if installed {
            self.rescan();
        }
        if relaunch.is_some() {
            self.start_launch();
        }
    }

    /// 给「自动」下载源量一次延迟。
    ///
    /// 四类（版本清单 / Fabric / Forge / NeoForge）并行测，各测官方与镜像
    /// 两条，谁快用谁。这件事必须放在后台线程里：探测最坏要等 8 秒超时，
    /// 卡在启动的第一帧就等于启动器打不开。
    fn start_mirror_probe(&mut self) {
        if self.mirror_probe_rx.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        self.mirror_probe_rx = Some(rx);
        std::thread::spawn(move || {
            aicraft_core::settings::Mirror::probe_all();
            let _ = tx.send(());
        });
    }
}

/// 重新认一遍某个版本挂的加载器，只更新那一条，不动别的。
///
/// 换完加载器不能整盘 rescan：那会清掉选中项、把滚动位置也弄回去，
/// 玩家刚点的那个版本会「跳走」。这枚标签只跟一份 json 有关，
/// 单独重算就够了。
fn refresh_loader_tag(versions: &mut [VersionEntry], game_dir: &Path, instance: &str) {
    let Some(entry) = versions.iter_mut().find(|v| v.name == instance) else {
        return;
    };
    let path =
        aicraft_core::instance::version_dir(game_dir, instance).join(format!("{}.json", instance));
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    entry.loader = aicraft_core::loader::detect_in_text(&text, instance).map(|(kind, _)| kind);
}

/// 把字节数写成给人看的单位。
/// 在资源管理器里打开一个目录，或者定位一个文件。
///
/// 子进程一律走 `spawn::silent`：这里只是扔个窗口出来，不需要等它，
/// 更不该因为 shell 弹一下黑框。
/// 游戏运行目录：隔离实例是 `versions/<名字>`，共享模式是 `.minecraft` 根。
///
/// 跟启动时 `LaunchConfig::with_instance_mode` 用的是同一个判断，
/// 所以这里算出来的目录，就是游戏真的会往里写 `logs/` 的那个。
///
/// 版本列表底部那张详情卡片撤掉之后，界面里已经没有直呼它的地方了
/// —— 那两枚「日志 / 崩溃日志」按钮挪进了管理页的「浏览更多」，
/// 那边直接拿 `State::root`。留着它是因为下面这几条路径规则本身还要被
/// `game_log_dir` / `game_crash_dir` 的用例钉住。
#[cfg(test)]
fn game_run_dir(game_dir: &Path, version: &str, isolated: bool) -> PathBuf {
    let mode = if isolated {
        aicraft_core::InstanceMode::Isolated
    } else {
        aicraft_core::InstanceMode::Shared
    };
    aicraft_core::instance::game_dir_for(game_dir, version, mode)
}

/// 这个实例的游戏日志目录。
///
/// 优先 `logs/`（`latest.log` 一类运行日志），退回实例目录本身
/// ——老版本（1.6 以前）把日志直接写在游戏根目录。
pub(crate) fn game_log_dir(run_dir: &Path) -> Option<PathBuf> {
    let logs = run_dir.join("logs");
    if logs.is_dir() {
        return Some(logs);
    }
    if run_dir.is_dir() {
        return Some(run_dir.to_path_buf());
    }
    None
}

/// 这个实例的崩溃报告目录。
///
/// 1.14 之后在 `crash-reports/`；更早的版本直接扔在游戏根目录，
/// 文件名形如 `crash-2026-10-30_21.55.12-client.txt`。两个都看一遍，
/// 有崩溃报告的那个优先。
pub(crate) fn game_crash_dir(run_dir: &Path) -> Option<PathBuf> {
    let reports = run_dir.join("crash-reports");
    if has_crash_files(&reports) {
        return Some(reports);
    }
    if has_crash_files(run_dir) {
        return Some(run_dir.to_path_buf());
    }
    if reports.is_dir() {
        return Some(reports);
    }
    None
}

fn has_crash_files(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry
            .file_name()
            .to_str()
            .map(|name| name.starts_with("crash-") && name.ends_with(".txt"))
            .unwrap_or(false)
    })
}

/// 这个实例的游戏目录本身（游戏把 `logs/`、`config/`、`screenshots/` 写在这里）。
///
/// 和上面两条日志路径一样，只认「盘上真有这个目录」：实例刚建、游戏还没
/// 跑过一次时版本目录可能并不存在，这时「浏览更多」里那一行该灰着，
/// 而不是点了弹一个空的资源管理器。
pub(crate) fn game_root_dir(run_dir: &Path) -> Option<PathBuf> {
    if run_dir.is_dir() {
        return Some(run_dir.to_path_buf());
    }
    None
}

/// 这个实例的 `config/` 目录（游戏与模组的配置文件）。
pub(crate) fn game_config_dir(run_dir: &Path) -> Option<PathBuf> {
    sub_dir(run_dir, "config")
}

/// 这个实例的 `screenshots/` 目录（游戏里按 F2 截的图）。
pub(crate) fn game_screens_dir(run_dir: &Path) -> Option<PathBuf> {
    sub_dir(run_dir, "screenshots")
}

/// `run_dir` 底下那个子目录；不存在、或者同名的是个文件，都算没有。
///
/// 只问不建：「浏览更多」是个入口，不是安装步骤。为了让人点一下就凭空
/// 在玩家盘上多出 `config/`、`screenshots/`，那是改盘的事，该由游戏自己
/// 或者安装流程决定。`is_dir()` 顺带把同名的普通文件挡掉 —— 那种路径交给
/// 资源管理器，只会弹一句「找不到」。
fn sub_dir(run_dir: &Path, name: &str) -> Option<PathBuf> {
    let dir = run_dir.join(name);
    if dir.is_dir() {
        return Some(dir);
    }
    None
}

fn open_in_explorer(path: &Path) {
    let mut cmd = aicraft_core::spawn::silent(aicraft_core::sysbin::windows_exe("explorer"));
    if path.is_dir() {
        cmd.arg(path);
    } else {
        cmd.arg(format!("/select,{}", path.display()));
    }
    let _ = cmd.spawn();
}

/// 用系统默认程序打开一个配置文件。
///
/// 走 `explorer.exe <路径>` 而不是 `notepad.exe`：`.properties` / `.toml`
/// 在玩家机器上可能关联给了别的编辑器，硬拉记事本等于替他做决定。
/// 文件不存在时先开目录 —— 双击一个不存在的路径，Windows 只会弹一句
/// 「找不到」，还不如直接把他带到该建文件的地方。
fn open_config_file(path: &Path) {
    if path.is_file() {
        open_in_explorer(path);
    } else if let Some(parent) = path.parent() {
        open_in_explorer(parent);
    }
}

/// 用系统默认浏览器打开一个网址。
///
/// 不拼 `cmd /c start`：那个要过一层 `cmd` 的引号规则，网址里带 `&` 就会被
/// 截断；`explorer.exe <url>` 直接把整串交给 shell 关联程序，干净。
///
/// 干净也是危险的那一面：`explorer.exe` 收的是「你想打开什么」，`file:///...`
/// 和 `\\主机\共享\x.exe` 都会被它当成「去把这个程序跑起来」。这些网址里有一半
/// 来自模组页上作者自己填的字段（源码、Wiki、Discord），所以先过白名单，
/// 只放行 `https://`（回环地址额外放行 `http://`）。
fn open_external_url(url: &str) {
    // 拿回来的是规整过的那一串，而不是原样的入参：检查过的和真交出去的
    // 必须是同一个字符串，否则首尾空白这类东西就白查了。
    let Some(url) = aicraft_core::transport::openable_url(url) else {
        logging::warn(format!("这个地址不是网页，没有打开：{}", url));
        return;
    };
    let mut cmd = aicraft_core::spawn::silent(aicraft_core::sysbin::windows_exe("explorer"));
    cmd.arg(&url);
    let _ = cmd.spawn();
}

/// 某个实例的 `mods/` 里都装了什么。
///
/// 拿两样东西：文件名，和 jar 里写的模组 id（读得出来才算）。前者对付
/// `[机械动力]create-1.21.1.jar` 这种改过名的，后者对付 `mod.jar` 这种
/// 看不出是谁的 —— 两边都收进来，`resources::same_mod` 才有东西可比。
///
/// 读 jar 失败不算错：坏包、占位文件、被别的程序占着都会走到这里，
/// 少一个名字顶多是「已经装了」那句提示没出来，不该让整页报错。
fn installed_mod_names(game_dir: &Path, instance: &str) -> Vec<String> {
    let dir = aicraft_core::modrinth::mods_dir(game_dir, instance);
    let mut out = Vec::new();
    for item in aicraft_core::instance::list_mods(&dir) {
        if let Some(name) = item.path.file_name().and_then(|n| n.to_str()) {
            out.push(name.to_string());
        }
        if let Ok(Some(identity)) = aicraft_core::modmeta::read(&item.path) {
            out.push(identity.id);
        }
    }
    out
}

/// 落点旁边是不是已经躺着一个同名文件。
///
/// 只认「装好了的那一份」：`.part` 是没下完的半截，`.part.lock` 是抢锁的
/// 标记，把它们当成「已经装了」会让玩家在断网续传时被问一句莫名其妙的
/// 「要替换吗」。
///
/// 比对走 [`crate::resources::same_mod`]：我们自己落盘时会加 `[中文名]` 前缀，
/// 玩家也可能把 `sodium.jar` 改成 `sodium-fabric-0.6.jar`，字面相等太窄。
fn existing_file(dest: &Path) -> Option<String> {
    let dir = dest.parent()?;
    let want = dest.file_name()?.to_str()?;
    for item in aicraft_core::instance::list_files(dir, &[]) {
        if item.name.ends_with(".part") || item.name.ends_with(".part.lock") {
            continue;
        }
        if crate::resources::same_mod(&item.name, want) {
            return Some(item.name);
        }
    }
    None
}

/// 新装的版本要不要当场隔出来。
///
/// 只看全局开关，不看版本目录里有什么 —— 「刚装好」本来就该是什么都没有：
/// 目录里没有 `options.txt`、`saves` 这些用户数据，`detect_mode` 一律回共享，
/// 于是管理页把模组装进 `.minecraft/mods`，玩家在设置里打开的隔离等于没开。
///
/// 建完之后再 `detect_mode` 就认得出来了，别处不用跟着改。
/// 返回这次新建了哪些目录；空表示本来就已经是隔离实例。
fn isolate_on_install(game_dir: &Path, version: &str, isolate: bool) -> Vec<PathBuf> {
    if !isolate || version.trim().is_empty() {
        return Vec::new();
    }
    // 版本目录得先在盘上：`ensure_instance` 连它一起建，可要是名字打错了
    // （或者某个只在清单里出现、还没装下来的版本），建出来就是一个空壳，
    // 版本列表里会冒出一条点开什么都没有的「版本」。
    if !aicraft_core::instance::version_dir(game_dir, version).is_dir() {
        return Vec::new();
    }
    match aicraft_core::ensure_instance(game_dir, version) {
        Ok(created) => {
            if !created.is_empty() {
                logging::info(format!(
                    "{} 按全局设置开成隔离实例（新建 {} 个目录）",
                    version,
                    created.len()
                ));
            }
            created
        }
        Err(e) => {
            logging::warn(format!("{} 的实例目录没建起来：{}", version, e));
            Vec::new()
        }
    }
}

/// 「这次装出来的版本」有哪些。
///
/// 带加载器的安装会发两次 `Installed`：先装原版、再换加载器。两次都得认出
/// 同一个名字，所以这里只读不改 —— 名字来自 `install_created`（取消时要删
/// 的那几份）与 `installing`（版本列表里正挂着「正在安装」的那一份）。
fn install_targets(install_created: &[String], installing: Option<&String>) -> Vec<String> {
    let mut names: Vec<String> = install_created.to_vec();
    if let Some(name) = installing {
        names.push(name.clone());
    }
    names.sort();
    names.dedup();
    names.retain(|name| !name.trim().is_empty());
    names
}
/// 改账号列表时最多等文件锁多久（毫秒）。
///
/// 这里跑在界面线程上，而锁的持有者可能正在跨五跳网络续期（最长 60 秒）。
/// 干等下去就是「点了没反应」，所以只给这么一点时间，等不到就直说。
const ACCOUNT_EDIT_WAIT_MS: u64 = 1000;

/// 等游戏窗口最多等多久（秒）。模组多的整合包，十几秒不进游戏很正常，
/// 给足余量；等超了也不杀游戏，只是启动器先留下。
const GAME_WINDOW_TIMEOUT_SECS: u32 = 180;

/// 等游戏窗口真正出现在屏幕上。`true` 表示等到了。
///
/// 为什么不用「进程起来了」当信号：点完启动到看见窗口之间要读几百个模组，
/// 十几秒是常态。启动器要是这时候已经退了，屏幕上一片安静，玩家会以为自己
/// 没点中，于是再点一次、开出第二个游戏进程 —— 存档就危险了。
/// 等窗口来再退，那一下才有明确的因果。
///
/// 判断手段是 `Get-Process` 的 `MainWindowHandle`：javaw 的窗口由 JVM 自己
/// 创建，窗口一出现这个整数就不再是 0，比盯日志里某一行稳。
/// 启动器这边 `unsafe_code = "forbid"`，不能直接调 `EnumWindows`，所以借
/// 一趟 PowerShell；它只起一个进程、在里面自己循环，比重开几十次便宜。
///
/// 不能直接 `cmd.status()` 干等：玩家在最后一步按了取消，这里得当场撒手，
/// 否则那颗按钮按下去只会安静地等满三分钟，然后照样把游戏放出去。
fn wait_for_game_window(pid: u32, cancel: &aicraft_core::cancel::CancelToken) -> bool {
    // 整条命令拼成一行、只用分号分隔。下面那几个反斜杠是 Rust 的字符串续行，
    // 编译期就被吃掉了，送到 PowerShell 手里的始终是完整的一行。
    // （别把它改成真·多行文本：PowerShell 不认反斜杠续行，那样每一行都会
    // 被当成独立命令，报一串 CommandNotFoundException，最后落到 `exit 3`。）
    let script = format!(
        "$d=(Get-Date).AddSeconds({timeout}); while((Get-Date) -lt $d) \
         {{ $p=Get-Process -Id {pid} -ErrorAction SilentlyContinue; \
         if(-not $p){{exit 2}}; if($p.MainWindowHandle -ne 0){{exit 0}}; \
         Start-Sleep -Milliseconds 250 }}; exit 3",
        timeout = GAME_WINDOW_TIMEOUT_SECS,
        pid = pid
    );

    let mut cmd = aicraft_core::spawn::silent(aicraft_core::sysbin::powershell());
    // 不要加 `-WindowStyle Hidden`：`spawn::silent` 已经带了
    // `CREATE_NO_WINDOW`，两者叠在一起时这台机器上的 PowerShell 会把
    // 退出码改成 -1（4294967295），那个 0 就永远等不到了。
    cmd.arg("-NoProfile").arg("-Command").arg(&script);
    if cancel.is_cancelled() {
        return false;
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            // 盯不上就别拖着玩家：按老样子直接退，至少不比以前差。
            logging::warn(format!("无法监视游戏窗口（{}），将按原样退出", e));
            return true;
        }
    };
    // 盯着子进程自己轮询：`status()` 会一直阻塞到脚本跑完，
    // 中途玩家按了取消也没人接得住。
    loop {
        if cancel.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return false;
        }
        match child.try_wait() {
            Ok(Some(status)) => return status.code() == Some(0),
            Ok(None) => std::thread::sleep(Duration::from_millis(150)),
            Err(e) => {
                logging::warn(format!("监视游戏窗口时出错（{}）", e));
                return false;
            }
        }
    }
}

/// 游戏退出之后，把启动器自己再拉起来。
///
/// 为什么用 PowerShell 而不是原地等：启动器马上要退出了，它自己的线程会跟着
/// 一起消失，所以「等游戏结束」这件事必须交给另一个进程去做。
/// `Wait-Process` 会阻塞到那个 pid 消失，然后 `Start-Process` 把启动器拉回来。
fn spawn_reopen_watcher(pid: u32) {
    let Ok(exe) = std::env::current_exe() else {
        logging::warn("无法记录启动器自身路径，游戏结束后不能自动返回");
        return;
    };
    // PowerShell 单引号字符串里，单引号要写两遍
    let path = exe.display().to_string().replace('\'', "''");
    let script = format!(
        "Wait-Process -Id {} -ErrorAction SilentlyContinue; Start-Sleep -Milliseconds 500; \
         Start-Process -FilePath '{}' -ArgumentList '{}'",
        pid, path, AFTER_GAME_FLAG
    );
    let mut cmd = aicraft_core::spawn::silent(aicraft_core::sysbin::powershell());
    cmd.arg("-NoProfile")
        .arg("-WindowStyle")
        .arg("Hidden")
        .arg("-Command")
        .arg(script);
    if let Err(e) = cmd.spawn() {
        logging::warn(format!("无法安排游戏结束后重启启动器：{}", e));
    }
}

/// 选的是「关闭启动器」这一档：游戏结束后启动器不回来了，可崩了还是得有人说一声。
///
/// 这一档不能把窗口拉回来 —— 玩家选的就是「别再回来」。但「游戏一闪就没了、
/// 屏幕上什么都没有」正是这次要修的那种沉默，所以让看门狗自己弹一个系统消息框：
/// 一句话说清出了事，再给他一条通往日志的路。
///
/// 为什么判断正常退出不用退出码：`WaitForExit()` 的 `ExitCode` 在
/// 「另起一个进程去等」这种情形下读不出来（实测是空的）。日志里那句
/// `Stopping!` 反而是 Minecraft 自己关停时一定会写的，比退出码可靠。
fn spawn_crash_watcher(pid: u32, log_path: &Path) {
    let script = crash_watcher_script(pid, log_path);
    let mut cmd = aicraft_core::spawn::silent(aicraft_core::sysbin::powershell());
    // 跟 `spawn_reopen_watcher` 一样：`spawn::silent` 已经带了 CREATE_NO_WINDOW，
    // 再叠 `-WindowStyle Hidden` 会把退出码搅坏，而且那样连消息框都出不来。
    cmd.arg("-NoProfile").arg("-Command").arg(script);
    if let Err(e) = cmd.spawn() {
        logging::warn(format!("无法安排游戏结束后的提示：{}", e));
    }
}

/// 看门狗要跑的那段 PowerShell。单独拎出来是为了能直接钉住它说了什么。
fn crash_watcher_script(pid: u32, log_path: &Path) -> String {
    // PowerShell 单引号字符串里，单引号要写两遍
    let log = log_path.display().to_string().replace(char::from(39), "''");
    // 三段判断，顺序有讲究：先等进程、再判「正常关停」、最后才弹。
    // 缺日志也照弹 —— 磁盘上没有这一份，恰恰是最需要有人开口的那种，
    // 只是话不一样（那时按「是」也不该去开一个不存在的文件）。
    format!(
        "Wait-Process -Id {pid} -ErrorAction SilentlyContinue; Start-Sleep -Milliseconds 300; \
         $have = Test-Path -LiteralPath '{log}'; \
         if ($have) {{ \
             $t = Get-Content -Raw -LiteralPath '{log}' -ErrorAction SilentlyContinue; \
             if ($t -and $t.Contains('Stopping!')) {{ exit 0 }} \
         }}; \
         Add-Type -AssemblyName System.Windows.Forms; \
         $why = '游戏异常退出，未走完正常的关停流程。'; \
         $btns = [System.Windows.Forms.MessageBoxButtons]::YesNo; \
         if (-not $have) {{ $why = '游戏意外退出，且未留下日志。'; \
             $btns = [System.Windows.Forms.MessageBoxButtons]::OK }}; \
         $msg = $why + [Environment]::NewLine + [Environment]::NewLine + \
                '日志：' + '{log}'; \
         if ($have) {{ $msg = $msg + [Environment]::NewLine + [Environment]::NewLine + \
                '是否现在打开这份日志？' }}; \
         $r = [System.Windows.Forms.MessageBox]::Show($msg, 'AICraft Launcher', $btns, \
              [System.Windows.Forms.MessageBoxIcon]::Warning); \
         if ($have -and $r -eq [System.Windows.Forms.DialogResult]::Yes) {{ \
             Start-Process -FilePath 'notepad.exe' -ArgumentList '{log}' }}"
    )
}

/// 队列一行的左右两块各占哪儿。
///
/// 分开算而不是交给同一个横向布局去挤：右边那一串（进度 / 速度 / 取消键）
/// 是右往左排的，宽度不够时它会从**左边**溢出，正好压到文件名上 ——
/// 长名字那一行看着就像两段字叠在一起。给右边留死宽度，左边就再也
/// 越不过去，名字太长只会自己截断。
fn download_row_columns(text: egui::Rect) -> (egui::Rect, egui::Rect) {
    // 272 = 取消键 56 + 速度 56 + 进度 150 + 两道间距与一点余量。
    // 进度那句最长是「9.9 MB / 99.9 MB（100%）」，量下来约 150。
    let split = (text.max.x - 272.0).max(text.min.x + 80.0);
    let left = egui::Rect::from_min_max(text.min, egui::pos2(split - 12.0, text.max.y));
    let right = egui::Rect::from_min_max(egui::pos2(split, text.min.y), text.max);
    (left, right)
}

/// 队列卡片上的一行：左边文件名，右边进度与「取消」。
///
/// 左右两块各占一条**算好的**矩形：交给同一个横向布局去挤，长文件名会把
/// 右边那串数字顶出去，最后两边叠在一起（截图里 carpet 那一行就是这么糊的）。
///
/// 返回 true 表示玩家点了取消 —— 真正的取消动作留给调用方做，
/// 这里不碰队列（借着一整份 `Queue` 画界面时再改它就是借两次）。
fn download_row(ui: &mut egui::Ui, row: &queue::RowView) -> bool {
    let mut cancel = false;
    // 行高 34：上面 22 是字，下面 3 是细进度条，中间留 9 的空。
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), 34.0),
        egui::Sense::hover(),
    );
    let text_rect = egui::Rect::from_min_max(
        rect.min,
        egui::pos2(rect.max.x, rect.max.y - 9.0),
    );

    // ---- 右边：进度、速度、取消键（从右往左排） ----
    let (left, right) = download_row_columns(text_rect);
    let mut right_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(right)
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
    );
    right_ui.spacing_mut().item_spacing.x = 8.0;
    // 已经结束的那几行不摆取消键：它点下去什么都不会发生。
    if !matches!(
        row.state,
        queue::JobState::Done | queue::JobState::Failed | queue::JobState::Cancelled
    ) {
        let label = if row.cancelling { "停止中…" } else { "取消" };
        if theme::small_ghost_button(&mut right_ui, label, !row.cancelling, 56.0).clicked() {
            cancel = true;
        }
    }
    if !row.speed.is_empty() {
        right_ui.label(
            egui::RichText::new(row.speed.clone())
                .size(11.0)
                .color(theme::accent_strong()),
        );
    }
    right_ui.add(
        egui::Label::new(
            egui::RichText::new(row.detail.clone())
                .size(11.0)
                .color(if row.state == queue::JobState::Failed {
                    theme::DANGER
                } else {
                    theme::TEXT_FAINT
                }),
        )
        .truncate(),
    );

    // ---- 左边：文件名。放不下就截断，绝不越过右边那块 ----
    let color = match row.state {
        queue::JobState::Failed => theme::DANGER,
        queue::JobState::Cancelled => theme::TEXT_FAINT,
        queue::JobState::Done => theme::TEXT_WEAK,
        _ => theme::TEXT,
    };
    let mut left_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(left)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    left_ui.add(
        egui::Label::new(egui::RichText::new(row.label.clone()).size(12.0).color(color))
            .truncate(),
    );

    // ---- 底下那条细进度：不占额外高度，扫一眼就知道谁快下完了 ----
    let track = egui::Rect::from_min_size(
        egui::pos2(rect.left(), rect.max.y - 3.0),
        egui::vec2(rect.width(), 3.0),
    );
    match row.frac {
        Some(frac) => {
            ui.painter()
                .rect_filled(track, egui::CornerRadius::same(2), theme::TRACK);
            let filled = egui::Rect::from_min_size(
                track.min,
                egui::vec2(track.width() * frac, track.height()),
            );
            ui.painter().rect_filled(
                filled,
                egui::CornerRadius::same(2),
                theme::accent_fill(),
            );
        }
        None => {
            // 没有总量：一条灰轨就够，别假装知道进度。
            ui.painter()
                .rect_filled(track, egui::CornerRadius::same(2), theme::TRACK);
            if row.state == queue::JobState::Running {
                ui.ctx().request_repaint();
            }
        }
    }

    cancel
}

/// 不知道百分比时的进度条：一条来回扫的光带。
///
/// 为什么不用 `egui::ProgressBar::animate(true)`：那个动画只是在填充条右端
/// 画一个跳动的圆弧，进度为 0 时整个填充宽度只有 2px，那个圆弧就缩在左上角
/// 一小团，看着像渲染坏了。这里自己画一条在轨道里来回走的带子，意思清楚得多
/// ——「还在动，但别问百分比」。
pub(crate) fn indeterminate_bar(ui: &mut egui::Ui, height: f32) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    let painter = ui.painter();

    // 轨道是胶囊：圆角取高度的一半，跟开关轨道同一条规则 —— 这条不是「一块面
    // 的圆角」，是按形状算出来的，所以不套那三档。
    let pill = egui::CornerRadius::same((rect.height() / 2.0) as u8);
    painter.rect_filled(rect, pill, theme::BG_BOTTOM);

    // 光带：宽度是轨道的 34%，位置用时间的正弦来回摆，周期约 1.6 秒。
    let time = ui.input(|i| i.time);
    let phase = (time * 1.28).sin() * 0.5 + 0.5; // 0..1 平滑往复
    let band_w = (rect.width() * 0.34).max(48.0);
    let travel = (rect.width() - band_w).max(0.0);
    let band_x = rect.left() + travel * phase as f32;
    let band = egui::Rect::from_min_size(
        egui::pos2(band_x, rect.top()),
        egui::vec2(band_w, rect.height()),
    );
    let clipped = painter.with_clip_rect(rect.intersect(ui.clip_rect()));
    clipped.rect_filled(
        band,
        egui::CornerRadius::same(theme::RADIUS_CARD),
        theme::accent_soft(),
    );
    clipped.rect_filled(
        band.shrink2(egui::vec2(0.0, 3.0)),
        egui::CornerRadius::same(theme::RADIUS_CHIP),
        theme::accent_fill(),
    );

    // 动画得自己催帧，否则界面不动它就不重绘。
    ui.ctx().request_repaint();
}

/// 头像的圆角比例：占边长的多少。26px 的头像对应约 4px 圆角。
///
/// 只求「方角被磨掉一点」的观感：再圆一档就变成圆脸，皮肤边缘的像素
/// 会被啃掉，头像就不像方块人了。
pub(crate) const AVATAR_ROUNDING: f32 = 0.14;

/// 把方形头像四周削成圆角，边缘按覆盖度做一点抗锯齿。
fn round_corners(pixels: &mut [u8], side: usize, radius: f32) {
    let r = radius.max(0.0);
    let edge = side as f32;
    for y in 0..side {
        for x in 0..side {
            // 每个像素取 4×4 子采样：像素艺术放大之后边缘本来就有台阶，
            // 再叠一层硬切会看到很明显的锯齿。
            let mut inside = 0.0;
            for sy in 0..4 {
                for sx in 0..4 {
                    let px = x as f32 + (sx as f32 + 0.5) / 4.0;
                    let py = y as f32 + (sy as f32 + 0.5) / 4.0;
                    let cx = px.clamp(r, edge - r);
                    let cy = py.clamp(r, edge - r);
                    let dx = px - cx;
                    let dy = py - cy;
                    if dx * dx + dy * dy <= r * r {
                        inside += 1.0;
                    }
                }
            }
            let alpha = (y * side + x) * 4 + 3;
            let cover = inside / 16.0;
            pixels[alpha] = (pixels[alpha] as f32 * cover).round() as u8;
        }
    }
}

/// 把 32×32 的 RGBA 头像变成一张纹理。
///
/// 用 `NEAREST` 而不是线性过滤：皮肤是像素画，放大时糊掉就没法认了。
fn skin_texture(ctx: &egui::Context, uuid: &str, head: &[u8]) -> Option<egui::TextureHandle> {
    // 边长不固定：纯 2D 是 32，带 3D 层的是 40（脸 32 铺在中间，四周留一圈给壳探出去）。
    // 画的时候按边长把整个方块放大，脸于是和 2D 头像一样大。
    let cells = head.len() / 4;
    let side = (cells as f64).sqrt() as usize;
    if side * side * 4 != head.len() || side < 8 {
        return None;
    }
    // 圆角在这儿削，而不是画的时候再裁：`Painter::image` 只认矩形，
    // 想在绘制阶段抠出圆角就得自己上遮罩，还不如一次做好让纹理本身是圆的。
    let mut pixels = head.to_vec();
    round_corners(&mut pixels, side, side as f32 * AVATAR_ROUNDING);
    let image = egui::ColorImage::from_rgba_unmultiplied([side, side], &pixels);
    Some(ctx.load_texture(
        format!("skin-{}", uuid),
        image,
        egui::TextureOptions::NEAREST,
    ))
}

/// 单个文件下载的完成比例。
///
/// 装游戏那条路按「第几个 / 共几个」走；这里只有一份文件，能算的只有字节。
/// 拿不到总量（老条目没写 size）就返回 `None`，界面据此画不确定条 ——
/// 编一个假的分母出来，条子会永远停在某个百分比上，比转圈更让人着急。
pub(crate) fn byte_frac(bytes: u64, goal: Option<u64>) -> Option<f32> {
    let goal = goal.filter(|g| *g > 0)?;
    Some((bytes as f32 / goal as f32).clamp(0.0, 1.0))
}

pub(crate) fn human_size(bytes: f64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes.max(0.0);
    let mut unit = 0usize;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{:.0} {}", value, UNITS[unit])
    } else {
        format!("{:.1} {}", value, UNITS[unit])
    }
}

/// 删掉 `dir` 下面所有 `.part`（下载中断留下的半截文件）。
///
/// 只往可能与下载有关的子目录里走，不把整个游戏目录翻一遍。
fn remove_part_files(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str())
                && matches!(name, "libraries" | "assets" | "versions" | "cache") {
                removed += remove_part_files(&path);
            }
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) == Some("part")
            && std::fs::remove_file(&path).is_ok()
        {
            removed += 1;
        }
    }
    removed
}

/// 安装一个官方版本。
///
/// `official_id` 是官方清单里的版本号，`instance` 是落盘的实例名
/// （也就是 `versions/<instance>/` 的目录名）。同一官方版本装多份时
/// 实例名不同即可；版本 JSON 里的 `id` 会被改写成实例名，官方版本号
/// 留在私有字段里，供「已装几份」这类统计使用。
// 参数多是安装这件事本身决定的（目标、源、并发、限速、取消、回报通道），
// 再拆一层结构体只是把同样的东西换个地方写。
#[allow(clippy::too_many_arguments)]
fn do_install(
    game_dir: &Path,
    official_id: &str,
    instance: &str,
    mirror: &Mirror,
    concurrency: usize,
    limit_kbps: Option<u32>,
    cancel: &aicraft_core::cancel::CancelToken,
    tx: &Sender<TaskMsg>,
) -> Result<(), String> {
    let send = |s: String| {
        let _ = tx.send(TaskMsg::Log(s));
    };

    if !aicraft_core::transport::curl_available() {
        return Err("未找到 curl.exe，无法下载".to_string());
    }

    // 先探一下游戏目录能不能写。不探的话要等清单、资源索引、几百 MB 都走完
    // 才会在「创建版本目录」那一步失败，白等一场。
    if !aicraft_core::settings::is_writable_dir(game_dir) {
        return Err(format!(
            "游戏目录无法写入：{}\n可能原因：启动器所在文件夹带有低完整性标记（沙箱或安全策略），进程被降权，无法写入其他位置。\n可尝试：将启动器移至其他文件夹后重新启动、以管理员身份运行，或在「版本管理 → 目录列表」中更换为可写入的游戏目录。",
            game_dir.display()
        ));
    }

    send("获取版本清单…".to_string());
    // 清单、版本 JSON、资源索引这三份「控制文档」决定后面所有下载的地址，
    // 先问官方、官方不通才退镜像，别让镜像替我们指路。
    let manifest = aicraft_core::install::fetch_manifest_preferring_official(*mirror)
        .map_err(|e| format!("获取版本清单失败: {}", e))?;

    let summary = manifest
        .find(official_id)
        .ok_or_else(|| format!("官方清单里没有版本 {}", official_id))?;
    let version_url = summary.url.clone();
    let version_sha1 = summary.sha1.clone();

    send(format!("下载 {} 的清单…", official_id));
    let version_json =
        aicraft_core::install::fetch_control_document(&version_url, version_sha1.as_deref(), *mirror)
            .map_err(|e| format!("下载版本 JSON 失败: {}", e))?;

    let parsed = parse_version(&version_json).map_err(|e| format!("解析版本 JSON 失败: {}", e))?;

    let index_text = if let Some(url) = &parsed.asset_index.url {
        send("下载资源索引…".to_string());
        Some(
            aicraft_core::install::fetch_control_document(
                url,
                parsed.asset_index.sha1.as_deref(),
                *mirror,
            )
            .map_err(|e| format!("下载资源索引失败: {}", e))?,
        )
    } else {
        None
    };

    let ctx = RuleContext::current();
    let plan = aicraft_core::install::plan_install_as(
        game_dir,
        &version_json,
        index_text.as_deref(),
        &ctx,
        Some(instance),
    )?;

    if plan.version_id != plan.official_id {
        send(format!(
            "装成新实例 {}（官方 {}）",
            plan.version_id, plan.official_id
        ));
    }

    send(format!(
        "需要下载 {} 个文件，约 {:.1} MB",
        plan.items.len(),
        plan.total_bytes as f64 / 1_048_576.0
    ));

    let tx_for_progress = tx.clone();
    let total = plan.items.len();
    let budget = aicraft_core::speed::Budget::new(limit_kbps);
    if let Some(kbps) = limit_kbps {
        send(format!(
            "下载限速 {}（总带宽，分给 {} 路并发）",
            aicraft_core::speed::describe(Some(kbps)),
            concurrency
        ));
    }
    let report = aicraft_core::install::execute_install_live(
        &plan,
        concurrency,
        mirror,
        &budget,
        cancel,
        &|ev| {
            if let aicraft_core::install::InstallProgress::Tick { done, bytes, .. } = ev {
                let _ = tx_for_progress.send(TaskMsg::Progress { done, total, bytes });
            }
        },
    )?;

    if report.cancelled {
        send("已取消，剩余文件不再下载".to_string());
        return Ok(());
    }

    send(format!(
        "完成：下载 {}，跳过 {}，失败 {}，共 {:.1} MB",
        report.downloaded,
        report.skipped,
        report.failed,
        report.bytes as f64 / 1_048_576.0
    ));

    if report.failed > 0 {
        for (path, msg) in report.failures.iter().take(5) {
            send(format!("  失败 {} — {}", path.display(), msg));
        }
        return Err(format!("{} 个文件下载失败", report.failed));
    }

    let _ = tx.send(TaskMsg::Installed);
    Ok(())
}

/// 把日志连同环境信息拼成一份可分享的文本。
///
/// 落盘位置由用户自己在「另存为」对话框里定，这里只负责内容 ——
/// 也就不再需要猜「哪个目录能写」。
fn log_text(
    log: &[logging::Entry],
    settings: &Settings,
    game_dir: &str,
    version: Option<&str>,
) -> String {
    let (_, pretty) = now_local();

    let mut text = String::new();
    text.push_str("AICraft Launcher 日志\n");
    text.push_str(&format!("版本: {}\n", env!("CARGO_PKG_VERSION")));
    text.push_str(&format!("导出时间: {} (UTC)\n", pretty));
    text.push_str(&format!("系统: {}\n", std::env::consts::OS));
    text.push_str(&format!("游戏目录: {}\n", game_dir));
    text.push_str(&format!("当前版本: {}\n", version.unwrap_or("(未选择)")));
    text.push_str(&format!("版本下载源: {}\n", settings.mirror.id()));
    text.push_str(&format!("下载并发: {}\n", settings.concurrency));
    text.push_str(&format!(
        "下载限速: {}\n",
        aicraft_core::speed::describe(settings.download_limit_kbps)
    ));
    text.push_str(&format!(
        "内存: 最大 {} MB（{}），最小 {}\n",
        settings.memory_mb(),
        if settings.auto_memory {
            "自动"
        } else {
            "手动"
        },
        settings
            .min_memory_mb
            .map(|m| format!("{} MB", m))
            .unwrap_or_else(|| "自动".to_string())
    ));
    text.push_str(&format!(
        "Java 路径: {}\n",
        settings
            .java_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "自动检测".to_string())
    ));
    if !settings.jvm_args.trim().is_empty() {
        text.push_str(&format!("JVM 参数: {}\n", settings.jvm_args.trim()));
    }
    text.push_str("\n----- 日志 -----\n");
    if log.is_empty() {
        text.push_str("(空)\n");
    }
    for entry in log {
        text.push_str(&format!(
            "{} {:<5} {}\n",
            logging::format_local(entry.at),
            entry.level.label(),
            entry.message
        ));
    }
    text
}

/// 日志显示阈值在界面上怎么写。
fn level_filter_text(level: Level) -> &'static str {
    level.text()
}

/// 日志文件常驻位置：`<数据目录>/logs/launcher.log`。
fn log_file_path() -> PathBuf {
    aicraft_core::settings::data_dir()
        .join("logs")
        .join("launcher.log")
}

/// 当前本地时间：（文件名用的 `20261027-233500`，可读的 `2026-10-27 23:35:00`）。
///
/// 文件名和正文都用本地时间：导出之后给人看的是「我什么时候导的」，
/// 而不是「UTC 的几点」，和日志正文里的时间戳也对得上。
fn now_local() -> (String, String) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (y, mo, d, h, mi, s) =
        aicraft_core::logging::parts_with_offset(secs, aicraft_core::logging::local_offset_secs());
    (
        format!("{:04}{:02}{:02}-{:02}{:02}{:02}", y, mo, d, h, mi, s),
        format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", y, mo, d, h, mi, s),
    )
}

/// 设置文件路径（`<exe 旁>/AICraftData/settings.json`，退到 `%APPDATA%\aicraft`）。
fn settings_path() -> PathBuf {
    aicraft_core::settings::default_path()
}

/// 启动时从设置里快照出来的参数，避免后台线程读到改到一半的设置。
struct LaunchOptions {
    max_memory_mb: u32,
    min_memory_mb: Option<u32>,
    extra_jvm_args: Vec<String>,
    java_path: Option<PathBuf>,
    /// 设置里记着的手工 Java 路径。
    ///
    /// 自动挑选时要连它们一起算：玩家自己挑过的 JDK 往往装在 `D:\Java`
    /// 这类扫不到的地方，只认常规位置就会出现「手动选能用、自动选找不到」。
    java_paths: Vec<PathBuf>,
    /// 要传给游戏的窗口尺寸；None 表示交给游戏自己决定。
    window_width: Option<u32>,
    window_height: Option<u32>,
    /// 以独占全屏启动。
    fullscreen: bool,
    /// 启动前把挑中的那个 Java 指定成「高性能显卡」（见 `aicraft_core::gpu`）。
    high_performance_gpu: bool,
    /// 设置里钉死的那个 Java 版本对不上、但玩家已经点头「仍然用它启动」。
    ///
    /// 只对这一次放行：每回启动都要重新问一遍，这是他要的。
    allow_java_mismatch: bool,
    /// 要不要按挑中的 Java 版本自动补一套 GC 调优参数。
    ///
    /// 和 `extra_jvm_args` 不是一回事：那些是玩家手写的，这些是启动器
    /// 替他按版本补的。关掉之后命令行回到「只有 -Xmx」的老样子。
    tune_jvm: bool,
}

/// 按设置算出这次该给游戏多大的窗口。
///
/// 实例自己带了一套就用它的，否则跟全局——和内存、Java、JVM 参数同一套口径。
///
/// 四种情况：
/// - 自动：不传，让游戏记住上次的大小；
/// - 指定宽高：照 `window_width/window_height` 传；
/// - 最大化：拿屏幕工作区尺寸当窗口尺寸。Minecraft 没有「最大化」参数，
///   铺满可用桌面就是这个意思（不是独占全屏）；
/// - 全屏：尺寸交给游戏，另由 [`is_fullscreen_for`] 决定要不要加 `--fullscreen`。
///
/// 工作区尺寸由 `screen::prefetch()` 在启动时后台量好；真走到这里还没量到
/// 就当场量一次（约 0.3 秒），宁可等一下也别让「最大化」无声失效。
fn window_size_for(
    own: &aicraft_core::instancecfg::InstanceConfig,
    settings: &Settings,
) -> (Option<u32>, Option<u32>) {
    // 实例自己有一套就听它的，否则跟全局。
    let (mode, width, height) = if own.follow_global {
        (settings.window_mode, settings.window_width, settings.window_height)
    } else {
        (own.window_mode, own.window_width, own.window_height)
    };
    match mode {
        aicraft_core::WindowMode::Auto | aicraft_core::WindowMode::Fullscreen => (None, None),
        aicraft_core::WindowMode::Fixed => (Some(width), Some(height)),
        aicraft_core::WindowMode::Maximized => match aicraft_core::screen::cached()
            .or_else(aicraft_core::screen::detect)
        {
            Some(area) => (Some(area.width), Some(area.height)),
            // 屏幕都量不到（远程桌面还没建好之类的），退回自动比传个瞎猜的尺寸强
            None => (None, None),
        },
    }
}

/// 这一份实例这次启动该用的内存 / JVM 参数 / Java。
///
/// 实例自己带了一套就用它的，否则跟全局。**只在这三项上分叉**：最小内存
/// 仍听全局（它是高级选项，实例页没有这一栏）。窗口与 JVM 调优各有自己的
/// 入口（[`window_size_for`] / [`tune_jvm_for`]），不从这里出去。
fn launch_config_for(
    own: &aicraft_core::instancecfg::InstanceConfig,
    settings: &Settings,
) -> (u32, Vec<String>, Option<PathBuf>) {
    if own.follow_global {
        // 自动模式下这里现算：设置页显示多少，启动时就给多少。
        // 用 `memory_mb()` 而不是 `max_memory_mb`，否则界面上写着
        // 「自动分配 4.0 GiB」、真跑起来还是旧的手动值。
        return (
            settings.memory_mb(),
            settings.extra_jvm_args(),
            settings.java_path.clone(),
        );
    }
    (own.memory_mb(), own.extra_jvm_args(), own.java_path.clone())
}

/// 这次要不要以独占全屏启动。实例自己有一套就听它的，否则跟全局。
fn is_fullscreen_for(
    own: &aicraft_core::instancecfg::InstanceConfig,
    settings: &Settings,
) -> bool {
    let mode = if own.follow_global {
        settings.window_mode
    } else {
        own.window_mode
    };
    mode == aicraft_core::WindowMode::Fullscreen
}

/// 这次要不要按挑中的 Java 版本自动补一套 GC 调优参数。
///
/// 实例自己有一套就听它的，否则跟全局。老配置文件里没有这一项，读出来是
/// `true`——与全局默认一致，升级之后行为不变。
fn tune_jvm_for(own: &aicraft_core::instancecfg::InstanceConfig, settings: &Settings) -> bool {
    if own.follow_global {
        settings.tune_jvm
    } else {
        own.tune_jvm
    }
}

/// 启动前校准账号：返回 (要用的账号, 面板上那句提示, 续期后的账号)。
///
/// 正版会话过期时用 refresh token 续一次，成功就把新账号回传给界面；
/// 续不了则退回离线——带着过期令牌进服，服务器只会报一句和本启动器
/// 毫无关系的「验证失败」，比直接说明更折磨人。
///
/// 那句提示是给**面板**的，不是给日志的：退成离线这件事必须摆在玩家眼前。
/// 早先它只走 `TaskMsg::Log`，玩家在启动弹窗上什么也看不见，进正版服务器
/// 被踢出来，原因还躺在没人会翻的日志里。
///
/// 第三方（皮肤站）账号另走一条：它们的令牌没有过期时间，`needs_renewal`
/// 恒为 false，所以失效了也看不出来，要等进服才暴露。这里先问一句 validate。
fn prepare_launch_account(
    current: Option<&Account>,
    fallback_name: &str,
    client_id: &str,
) -> (Account, Option<String>, Option<Account>) {
    let Some(current) = current else {
        return (Account::offline(fallback_name), None, None);
    };

    let path = store::default_path();
    let saved = AccountStore::load_or_default(&path);
    let Some(stored) = saved.find(&current.uuid).cloned() else {
        return (current.clone(), None, None);
    };

    if let Some(root) = stored.api_root.clone() {
        let client = stored.client_token.clone().unwrap_or_default();
        match aicraft_core::auth::yggdrasil::validate(
            &auth::CurlHttp,
            &root,
            &stored.access_token,
            &client,
        ) {
            // 还有效：原样进游戏，不必白跑一次续期。
            Ok(true) => return (current.clone(), None, None),
            // 服务器说这个令牌不作数了，往下走续期。
            Ok(false) => {}
            // 问不出来（断网、皮肤站挂了）不能当成失效：那会把本来好好的账号
            // 推去续期，续期再失败就白白退成离线，玩家莫名其妙进不了正版服。
            Err(e) => {
                return (
                    current.clone(),
                    Some(format!(
                        "未能向 {} 确认登录状态（{}），本次按原状态启动。",
                        root, e.detail
                    )),
                    None,
                );
            }
        }
    } else if !stored.needs_renewal(store::now_unix()) {
        // 正版：按过期时间提前续。一次完整安装可能十几分钟，等真过期就晚了。
        return (current.clone(), None, None);
    }

    // 缺凭据就别白跑一趟网络。注意 client id 只有微软那条路要 —— 皮肤站的续期
    // 用的是它自己发的 clientToken，拿 MSA 的 client id 去卡它，会把一个本来
    // 续得上的第三方账号直接判成离线。
    let microsoft = stored.api_root.is_none();
    let missing_client_id = microsoft && client_id.trim().is_empty();
    if missing_client_id || !stored.can_refresh() {
        return (
            Account::offline(fallback_name),
            Some(format!(
                "{} 的登录已过期，且没有可续期的凭据，本次只能以离线身份进入。",
                stored.name
            )),
            None,
        );
    }

    // 续期和存盘在同一把锁里做完：这里正握着玩家的启动请求，
    // 不能读一份旧的、算完再整体盖回去。
    // 启动前校准：锁里复查一遍，别人刚续过就不再来一次。
    match store::renew_in_place(&path, &current.uuid, &auth::CurlHttp, client_id, false, |_| {}) {
        Ok(stored) => {
            let account = stored.to_account();
            let note = format!("登录即将过期，已提前完成续期（{}）。", account.username);
            (account.clone(), Some(note), Some(account))
        }
        Err(store::RenewError::Auth(e)) => (
            Account::offline(fallback_name),
            Some(format!(
                "续期未能完成（{}），本次以离线身份启动，将无法进入正版服务器。",
                describe_auth_error(e)
            )),
            None,
        ),
        Err(store::RenewError::Store(e)) => (
            Account::offline(fallback_name),
            Some(format!(
                "续期未能完成（{}），本次以离线身份启动，将无法进入正版服务器。",
                e
            )),
            None,
        ),
    }
}

/// 启动一共分几步。界面按它算比例，所以这里是唯一的刻度来源。
///
/// 第一步在 `start_launch` 里发（续正版会话），剩下几步在 `do_launch` 里。
const LAUNCH_STEPS: usize = 6;

/// 报告「启动走到第几步」。步骤编号从 1 开始。
fn report_launch_step(tx: &Sender<TaskMsg>, step: usize, label: &str) {
    let _ = tx.send(TaskMsg::LaunchPhase {
        step,
        total: LAUNCH_STEPS,
        label: label.to_string(),
    });
}

/// 玩家按了「取消启动」时，这条任务报回来的那句话。
///
/// 界面按它把日志写成「已取消启动」而不是红色的「失败」——玩家自己停的事，
/// 不该看起来像出了故障。
const CANCELLED: &str = "已取消启动";

/// 版本不在支持范围时的启动日志。范围文案取自 core，与面板提示同源，避免两处口径漂移。
fn offline_skin_unsupported_log(base_version: &str) -> String {
    format!(
        "离线皮肤：版本 {} 不受支持（仅支持 {}），本次使用原版默认皮肤",
        base_version,
        aicraft_core::offline_skin::SUPPORTED_VERSIONS
    )
}

/// 这次启动要不要给账户注入离线皮肤的系统属性。
///
/// 三个条件缺一不可：纯离线账户（`user_type == "legacy"` 且没挂第三方
/// 皮肤站）、原版版本在受支持范围内、磁盘上确实存着这个 UUID 的皮肤配置
/// 与贴图。正版（`msa`）与第三方（`mojang` + `api_root`）在这里直接
/// 返回 false，启动参数不会多出任何一个字。
fn offline_skin_applies(account: &Account, base_version: &str, accounts_dir: &Path) -> bool {
    account.user_type == "legacy"
        && account.api_root.is_none()
        && aicraft_core::offline_skin::api_hosts_for(base_version).is_some()
        && aicraft_core::offline_skin::load(accounts_dir, &account.uuid).is_some()
        && aicraft_core::offline_skin::png_path(accounts_dir, &account.uuid).is_file()
}

/// 执行启动。返回游戏是否正常退出。
///
/// cancel 在每一步之间看一眼：启动那几步里有解压、有等待进程，
/// 一旦玩家喊停，能停的都在下一步之前停住，别把半截东西留在盘上。
#[allow(clippy::too_many_arguments)]
fn do_launch(
    game_dir: &Path,
    entry: &VersionEntry,
    account: &Account,
    opts: &LaunchOptions,
    mode: aicraft_core::InstanceMode,
    launcher_mode: aicraft_core::LauncherMode,
    cancel: &aicraft_core::cancel::CancelToken,
    tx: &Sender<TaskMsg>,
) -> Result<(), String> {
    let log = |s: String| {
        let _ = tx.send(TaskMsg::Log(s));
    };

    // 这次启动从哪一刻开始算。判断崩溃报告是不是「这一局新写的」全靠它 ——
    // 上一局留在 crash-reports/ 里的旧报告要是被当成这次的，
    // 玩家会照着一条早已修好的错误去改模组。
    let started_at = std::time::SystemTime::now();

    log(format!("加载 {}", entry.name));
    report_launch_step(tx, 2, "读取版本清单…");
    if cancel.is_cancelled() {
        log("取消启动：还没开始读清单".to_string());
        return Err(CANCELLED.to_string());
    }
    // 走继承链：Forge / NeoForge / Fabric 的实例只声明加载器差异，
    // 主类、库、资源索引都在父版本（原版）里。
    let chain = aicraft_core::version::load_chain_from_dir(game_dir, &entry.name)
        .map_err(|e| format!("读取版本链失败: {}", e))?;
    let legacy = chain.last().and_then(|raw| raw.minecraft_arguments.clone());
    let resolved = resolve::resolve(&chain)
        .map_err(|e| format!("合并失败: {}", e))?
        .with_legacy_arguments(legacy);

    report_launch_step(tx, 3, "挑选 Java 运行时…");
    if cancel.is_cancelled() {
        log("取消启动：清单还没读完".to_string());
        return Err(CANCELLED.to_string());
    }
    // 这个版本要哪个主版本。清单里没写就当 17 —— 和别处一个口径，
    // 猜大了会在老机器上开不出窗口，猜小了还能跑。
    let needed = resolved.java_version.major_version.unwrap_or(17);
    // Java：设置里指定了就用它，否则按版本需要的 Java 版本自动挑
    // 挑中的这份 Java 是几版，调优参数要按它来挑（`UseCompactObjectHeaders`
    // 这类参数老版本根本不认，塞进去直接起不来）。
    let (java_path, java_major) = match &opts.java_path {
        Some(path) if path.is_file() => {
            // 钉死的那份到底是不是这个版本要的，得真去问它自己一句 ——
            // 路径里的「21」「25」说明不了任何事，改过名的 jre 也有的是。
            let actual = java::probe_java(path).map(|runtime| runtime.major_version);
            let verdict = java_verdict(needed, actual);
            if verdict != JavaVerdict::Match && !opts.allow_java_mismatch {
                // 不替玩家做主：他要的是「每次启动都提醒」。
                // 报给界面，由它问一句「确定要用这个吗」。
                let _ = tx.send(TaskMsg::JavaMismatch {
                    major: needed,
                    path: path.clone(),
                    actual,
                });
                return Err(match actual {
                    Some(actual) if actual < needed => format!(
                        "设置中指定的 Java {} 低于此版本要求的 Java {}，无法启动",
                        actual, needed
                    ),
                    Some(actual) => format!(
                        "设置中指定的 Java {} 与此版本要求的 Java {} 不符",
                        actual, needed
                    ),
                    None => format!(
                        "无法识别设置中指定的 Java 版本，此版本要求 Java {}",
                        needed
                    ),
                });
            }
            if verdict != JavaVerdict::Match {
                log(format!(
                    "按用户选择继续使用该 Java（此版本要求 Java {}）",
                    needed
                ));
            }
            log(format!("使用设置中指定的 Java：{}", path.display()));
            (path.clone(), actual)
        }
        Some(path) => {
            return Err(format!("设置中指定的 Java 不存在：{}", path.display()));
        }
        None => {
            // 常规位置 + 玩家手工加过的路径 + 官方启动器自带的那份，
            // 和设置页列表用同一套口径，免得两处给出不一样的答案。
            let runtimes = java::detect_all_for(Some(game_dir), &opts.java_paths);
            let Some((runtime, choice)) = java::pick_java_choice(&runtimes, needed) else {
                // 别只留一句「找不到运行时」——玩家不知道去哪找。
                // 报给界面，由它问一句「要不要我下给你」。
                let _ = tx.send(TaskMsg::JavaMissing { major: needed });
                return Err(format!(
                    "此版本要求 Java {}，本机未找到（可由启动器安装）",
                    needed
                ));
            };
            if let Some(notice) = choice.notice() {
                log(notice);
            }
            log(format!(
                "使用 Java {}（{}）",
                runtime.major_version,
                runtime.path.display()
            ));
            (runtime.path.clone(), Some(runtime.major_version))
        }
    };

    // 显卡首选项要在进程起来之前写好：游戏一旦初始化 D3D，读的就是那一刻
    // 注册表里的值，之后再改对这次运行没用。写失败不拦启动——大不了跑核显，
    // 总比一句「启动失败」强。
    // 关掉开关时也走一遍：这样上次写进去的那条会被撤掉，不用玩家自己去
    // Windows 设置里找回来。只在真的要变时才动注册表，平时这一句是空的。
    if let Some(note) = aicraft_core::gpu::ensure(&java_path, opts.high_performance_gpu) {
        log(note);
    }

    // 客户端 jar
    let jar_id = resolved
        .jar_id
        .clone()
        .unwrap_or_else(|| resolved.id.clone());
    let candidate = game_dir
        .join("versions")
        .join(&jar_id)
        .join(format!("{}.jar", jar_id));
    let client_jar = if candidate.is_file() {
        Some(candidate)
    } else {
        None
    };

    let mut cfg = LaunchConfig::new(game_dir);
    cfg = cfg.with_instance_mode(game_dir, &entry.name, mode);
    // 第三方账号必须挂 authlib-injector，否则游戏会拿这台皮肤站的令牌
    // 去问 Mojang，得到一句和本启动器毫无关系的「验证失败」。
    if let Some(root) = &account.api_root {
        // injector 的位置要和下载它时用的目录一致（登录流程里用账号目录），
        // 否则下载完这边还是找不到。
        let injector =
            aicraft_core::auth::yggdrasil::injector_path(&aicraft_core::settings::accounts_dir());
        if !injector.is_file() {
            return Err(format!(
                "缺少 authlib-injector：{}。前往「账户 → 第三方登录」重新登录一次即可自动下载。",
                injector.display()
            ));
        }
        log(format!("第三方认证：{}", root));
        cfg.injected_jvm_args
            .push(aicraft_core::auth::yggdrasil::agent_argument(
                &injector, root,
            ));
    }
    cfg.client_jar = client_jar;
    cfg.max_memory_mb = Some(opts.max_memory_mb);
    cfg.min_memory_mb = opts.min_memory_mb;
    // 关掉调优就是 `None`：`build_plan` 见到它才补 -Xms 与 GC 参数。
    cfg.java_major = if opts.tune_jvm { java_major } else { None };
    if let Some(major) = cfg.java_major {
        log(aicraft_core::describe_tuning(major, opts.max_memory_mb));
    }
    cfg.extra_jvm_args = opts.extra_jvm_args.clone();

    // 离线皮肤：只有「纯离线账户（legacy + 无第三方皮肤站）＋ 保存过皮肤 ＋
    // 版本在支持范围内」才拉起本地只读会话服务，并往 JVM 参数里加成套的
    // `-Dminecraft.api.*.host`。正版、第三方账户与未配置的离线账户一律
    // 不碰这段，启动参数逐字不变。服务起不来也只记一条日志，照原路径启动。
    // 这组属性放进 `override_jvm_args`（排在玩家手写的 `extra_jvm_args`
    // 之后）：玩家设置里可能残留 MSP 等代理的 `-Dminecraft.api.*.host`，
    // JVM 对同名 `-D` 取后出现的那个，排在前面会被它们盖掉。
    let mut offline_skin_helper: Option<aicraft_core::offline_skin::SkinHelper> = None;
    if account.user_type == "legacy" && account.api_root.is_none() {
        let accounts_dir = aicraft_core::settings::accounts_dir();
        // 原版版本号取继承链的根：子实例名（比如「生存整合包」）不是游戏版本。
        let base_version = chain
            .first()
            .map(|raw| raw.id.as_str())
            .unwrap_or(entry.name.as_str());
        let saved = aicraft_core::offline_skin::load(&accounts_dir, &account.uuid);
        if saved.is_some() && aicraft_core::offline_skin::api_hosts_for(base_version).is_none() {
            log(offline_skin_unsupported_log(base_version));
        } else if let Some(skin) = saved
            && offline_skin_applies(account, base_version, &accounts_dir)
        {
            match aicraft_core::offline_skin::SkinHelper::start(
                &accounts_dir,
                &account.uuid,
                &account.username,
                skin.variant,
            ) {
                Ok(helper) => {
                    match aicraft_core::offline_skin::api_host_args(
                        base_version,
                        helper.base_url(),
                    ) {
                        Some(args) => {
                            cfg.override_jvm_args.extend(args);
                            log(format!(
                                "离线皮肤：已为 {} 启用本地皮肤服务（{}）",
                                account.username,
                                helper.base_url()
                            ));
                            offline_skin_helper = Some(helper);
                        }
                        None => {
                            log("离线皮肤：该版本没有可用的系统属性，本次使用原版默认皮肤"
                                .to_string());
                        }
                    }
                }
                Err(e) => {
                    log(format!(
                        "离线皮肤服务启动失败，本次按原版默认皮肤启动：{}",
                        e
                    ));
                }
            }
        }
    }
    cfg.window_width = opts.window_width;
    cfg.window_height = opts.window_height;
    cfg.fullscreen = opts.fullscreen;
    cfg.natives_dir = game_dir
        .join("versions")
        .join(&entry.name)
        .join("natives-lib");

    log(format!(
        "实例模式：{}（游戏目录：{}）",
        mode.as_str(),
        cfg.game_dir.display()
    ));

    report_launch_step(tx, 4, "拼装启动参数…");
    if cancel.is_cancelled() {
        log("取消启动：Java 还没挑好".to_string());
        return Err(CANCELLED.to_string());
    }
    let plan = launch::build_plan(&resolved, account, &cfg);

    // natives
    report_launch_step(tx, 5, "解压游戏原生库…");
    if cancel.is_cancelled() {
        log("取消启动：参数还没拼完".to_string());
        return Err(CANCELLED.to_string());
    }
    let ctx = RuleContext::current();
    let natives = launch::natives_to_extract(&resolved, &ctx, &cfg);
    if !natives.is_empty() {
        // 落点听计划的：26.2+ 的清单把 java.library.path 写成
        // `${natives_directory}/java`，dll 就得放进那一层。
        log(format!("解压 natives -> {}", plan.natives_dir.display()));
        aicraft_core::extract_natives(&natives, &plan.natives_dir)
            .map_err(|e| format!("natives 解压失败: {}", e))?;
    }

    report_launch_step(tx, 6, "拉起游戏进程…");
    if cancel.is_cancelled() {
        log("取消启动：原生库还没解压完".to_string());
        return Err(CANCELLED.to_string());
    }
    log("正在启动…".to_string());
    let mut cmd = aicraft_core::spawn::silent(java_path);
    for a in plan.to_argv() {
        cmd.arg(a);
    }
    // 进程工作目录跟着实例走，避免模组里的相对路径写到根目录
    cmd.current_dir(&cfg.game_dir);

    // 启动器是 GUI 子系统，没有控制台可写。不把游戏的 stdout/stderr 接住，
    // 它在窗口出现之前说的话就随进程一起消失了 —— 而加载器拒绝启动时，
    // 说的正是那几句话。接进文件，`modissue::diagnose` 会把它当成候选日志读。
    let capture = aicraft_core::modissue::capture_path(&cfg.game_dir);
    if let Some(parent) = capture.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::File::create(&capture) {
        Ok(file) => {
            // 两个句柄指向同一个文件、共用同一个写位置，stdout 与 stderr
            // 交错落盘时不会互相盖掉。
            let stderr = file.try_clone().ok();
            cmd.stdout(std::process::Stdio::from(file));
            if let Some(stderr) = stderr {
                cmd.stderr(std::process::Stdio::from(stderr));
            }
        }
        Err(e) => log(format!("未能建立启动日志 {}：{}", capture.display(), e)),
    }

    let mut child = cmd.spawn().map_err(|e| format!("启动失败: {}", e))?;
    let pid = child.id();
    // 把游戏 PID 交给辅助进程：它每半秒看一眼，游戏退出就自己收工。
    // 启动器随后按设置退出（Reopen / 关闭）也不影响它继续守着这一局。
    if let Some(helper) = offline_skin_helper.as_mut() {
        helper.watch_game(pid);
    }

    // 先把 pid 交出去：按设置，启动器可能马上就要退出，
    // 而「等游戏结束再回来」得靠这个 pid 交给别的进程去做。
    let _ = tx.send(TaskMsg::GameRunning(pid));

    // 进程刚起来那一下也可能已经按了取消：这时候游戏正在读模组，
    // 窗口还没出来，但进程是实打实在跑的，得收掉。
    if cancel.is_cancelled() {
        stop_game(&mut child);
        log("取消启动：游戏进程已结束".to_string());
        let _ = tx.send(TaskMsg::GameWindow { pid, shown: false });
        return Err(CANCELLED.to_string());
    }

    if launcher_mode != aicraft_core::LauncherMode::KeepOpen {
        // 等窗口真的出来再让界面关。进程起来只是一瞬间的事，
        // 玩家眼里「还没反应」的那十几秒全在窗口出现之前。
        let shown = wait_for_game_window(pid, cancel);
        if cancel.is_cancelled() {
            stop_game(&mut child);
            log("取消启动：游戏进程已结束".to_string());
            let _ = tx.send(TaskMsg::GameWindow { pid, shown: false });
            return Err(CANCELLED.to_string());
        }
        if shown {
            log("游戏窗口已出现，启动器将按设置退出".to_string());
            // 「游戏结束后拉回来」这一档：启动器马上就要退出了，得先留下话，
            // 告诉下一个窗口「这一局跑在哪儿、从几点开始」。不写这张纸条，
            // 被拉回来的启动器什么都不知道 —— 游戏崩了它也只会安静地坐着。
            match launcher_mode {
                aicraft_core::LauncherMode::Reopen => {
                    aicraft_core::modissue::arm_pending(&cfg.game_dir, started_at);
                }
                // 「关闭启动器」这一档没有人会回来读那张纸条，可它同样需要有人
                // 在游戏崩掉的时候说一句话。让看门狗直接弹一个系统消息框，
                // 附一条通往 latest.log 的路。
                aicraft_core::LauncherMode::Close => {
                    spawn_crash_watcher(pid, &cfg.game_dir.join("logs").join("latest.log"));
                }
                aicraft_core::LauncherMode::KeepOpen => {}
            }
        } else {
            log("未等到游戏窗口出现，启动器保持运行".to_string());
            // 窗口没出来有两种：进程自己先退了（多半是加载器拒绝了启动），
            // 或者只是模组太多还没读完。前者读得出原因，后者读不出 ——
            // 读不出时 `diagnose` 返回 None，界面就什么都不弹。
            if matches!(child.try_wait(), Ok(Some(_))) {
                report_launch_issue(tx, diagnose_launch(&cfg.game_dir, started_at));
            }
        }
        let _ = tx.send(TaskMsg::GameWindow { pid, shown });
        // 不等了。丢下的子进程不会跟着启动器一起退出。
        return Ok(());
    }

    // 选的是「关掉启动器等游戏退出」：这里同样不能死等，
    // 玩家中途按取消就得把游戏收掉，而不是等到它自己关掉窗口。
    let status = loop {
        if cancel.is_cancelled() {
            stop_game(&mut child);
            log("取消启动：游戏进程已结束".to_string());
            return Err(CANCELLED.to_string());
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(200)),
            Err(e) => return Err(format!("等待进程失败: {}", e)),
        }
    };

    // 这里不能只看退出码。
    //
    // Minecraft 崩溃时会弹一个崩溃界面，等玩家点掉它才退出 —— 那一路是
    // **正常**返回 0 的。只看退出码的话，玩家关掉崩溃界面、回来看见启动器
    // 好好的，什么都不知道。真正说明问题的是日志有没有写到 `Stopping!`。
    if let Some(issue) = aicraft_core::modissue::verdict(&cfg.game_dir, started_at) {
        // 退出码只说「不是 0」，说不出为什么。日志里才有为什么。
        report_launch_issue(tx, issue);
        return Err(format!("游戏异常退出: {}", status));
    }
    log("游戏已正常退出".to_string());
    Ok(())
}

/// 启动阶段就失败时的那一份说明：诊断得出就照实说，读不出也照样给一张脸。
fn diagnose_launch(run_dir: &Path, started_at: std::time::SystemTime) -> aicraft_core::modissue::Issue {
    aicraft_core::modissue::diagnose(run_dir, &[], Some(started_at))
        .unwrap_or_else(|| aicraft_core::modissue::unexplained(run_dir))
}

/// 读完日志，把「为什么没起来」送回界面。
///
/// 这一步**不阻塞**也**不报错**：诊断纯属锦上添花，读不出就安静地什么都不做，
/// 免得把一句「没能诊断出原因」盖在真正的失败信息上面。
fn report_launch_issue(tx: &Sender<TaskMsg>, issue: aicraft_core::modissue::Issue) {
    // 读不出原因也要说一声：游戏一闪而过、盘上什么都没有 —— 玩家看到的只是
    // 「没反应」。沉默等于让他自己去猜该看哪儿，所以哪怕只是一张「没找到
    // 原因」的弹窗，也要把日志和崩溃报告的位置摆到他面前。
    let _ = tx.send(TaskMsg::Log(format!("启动失败：{}", issue.summary())));
    let _ = tx.send(TaskMsg::LaunchIssue(issue));
}

/// 把这张弹窗里的话拼成一段纯文本，交给「复制详情」。
///
/// 顺序照弹窗从上到下：结论 → 明细 → 原文 → 建议 → 文件位置。
/// 玩家贴去论坛问人的时候，这一整段就是别人需要知道的全部。
fn issue_report_text(issue: &aicraft_core::modissue::Issue) -> String {
    let mut out = String::new();
    out.push_str(issue.kind.title());
    out.push('\n');
    out.push_str(issue.kind.hint());
    out.push('\n');
    for line in &issue.details {
        out.push_str(line.trim_start_matches('·').trim_start());
        out.push('\n');
    }
    if let Some(said) = &issue.diagnosis {
        out.push_str("\n诊断结论：");
        out.push_str(said);
        out.push('\n');
    }
    if let Some(blamed) = &issue.blamed {
        out.push_str(&format!("报告中点名：{}\n", blamed));
    }
    if !issue.advice.is_empty() {
        out.push_str("\n建议的处理方式：\n");
        for line in &issue.advice {
            out.push_str("- ");
            out.push_str(line);
            out.push('\n');
        }
    }
    if let Some(log) = &issue.log_file {
        out.push_str(&format!("\n日志：{}\n", log.display()));
    }
    if let Some(report) = &issue.report {
        out.push_str(&format!("崩溃报告：{}\n", report.display()));
    }
    out
}

/// 取消启动时，把已经拉起来的游戏收掉。
///
/// 走到第 6 步时进程已经在跑了（模组多的整合包这时候正在读配置，窗口还没出来）。
/// 玩家按的是「取消启动」，屏幕后面不该留一个自己都不知道自己不该启动的游戏——
/// 那玩意儿过十几秒照样会开出窗口来。
fn stop_game(child: &mut std::process::Child) {
    // 已经自己退了就别再补一刀，`kill` 对着尸体只会报一句没用的错。
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    if let Err(e) = child.kill() {
        logging::warn(format!("结束游戏进程失败：{}", e));
        return;
    }
    let _ = child.wait();
}

/// 把版本 JSON 解析成可校验的描述。
///
/// `do_verify` / `do_repair` / `do_launch` 都需要这一步，
/// 抽出来避免三处重复同一段解析。
///
/// 走的是**继承链**：装完 Forge / NeoForge / Fabric 之后，子版本的清单里
/// 只有加载器那点差异，主类、库、资源索引全在父版本（原版）里。
/// 只解析子版本会得到一份缺 jar、缺 assetIndex 的半成品。
fn load_resolved(
    game_dir: &Path,
    entry: &VersionEntry,
) -> Result<aicraft_core::ResolvedVersion, String> {
    let chain = aicraft_core::version::load_chain_from_dir(game_dir, &entry.name)
        .map_err(|e| format!("读取版本链失败: {}", e))?;
    // 旧格式的 `minecraftArguments` 只取链尾（用户实际点的那个版本），
    // 父版本的原版清单里通常也有，但那属于「合并后被覆盖」的字段。
    let legacy = chain.last().and_then(|raw| raw.minecraft_arguments.clone());
    resolve::resolve(&chain)
        .map_err(|e| format!("合并失败: {}", e))
        .map(|v| v.with_legacy_arguments(legacy))
}

/// 执行资源校验。
fn do_verify(game_dir: &Path, entry: &VersionEntry, tx: &Sender<TaskMsg>) -> Result<(), String> {
    let send = |s: String| {
        let _ = tx.send(TaskMsg::Log(s));
    };

    let resolved = load_resolved(game_dir, entry)?;

    let ctx = RuleContext::current();
    let report = aicraft_core::verify_version(
        game_dir,
        &resolved,
        &ctx,
        aicraft_core::VerifyMode::Existence,
    );

    send(format!(
        "检查 {} 个文件，assets 正常 {}，库正常 {}",
        report.checked, report.assets_ok, report.libs_ok
    ));

    if report.is_clean() {
        send("[完成] 全部完整".to_string());
    } else {
        send(format!("[警告] 发现 {} 个问题", report.total_problems()));
        for item in report.problems.iter().take(10) {
            send(format!(
                "  {} {}",
                item.reason.as_str(),
                item.path.display()
            ));
        }
        if report.problems.len() > 10 {
            send(format!("  … 其余 {} 项", report.problems.len() - 10));
        }
    }

    // 数目回给界面：有缺失就弹一句「要不要补全」，没有就什么也别做。
    let _ = tx.send(TaskMsg::Verified {
        version: entry.name.clone(),
        problems: report.total_problems(),
    });
    Ok(())
}

/// 校验并补全缺失文件。
fn do_repair(
    game_dir: &Path,
    entry: &VersionEntry,
    mirror: &Mirror,
    concurrency: usize,
    limit_kbps: Option<u32>,
    tx: &Sender<TaskMsg>,
) -> Result<(), String> {
    let send = |s: String| {
        let _ = tx.send(TaskMsg::Log(s));
    };

    let resolved = load_resolved(game_dir, entry)?;

    // 先确认 curl 可用：它是唯一的传输后端，缺了就不必白跑一遍校验
    if !aicraft_core::transport::curl_available() {
        return Err("未找到 curl.exe，无法下载。Windows 10 1803 及以上版本应自带该程序。".to_string());
    }

    send("正在校验…".to_string());
    let ctx = RuleContext::current();
    let report = aicraft_core::verify_version(
        game_dir,
        &resolved,
        &ctx,
        aicraft_core::VerifyMode::Existence,
    );

    if report.is_clean() {
        send("[完成] 全部完整，无需下载".to_string());
        return Ok(());
    }

    send(format!("发现 {} 个问题，开始下载", report.total_problems()));

    // 下载前先清掉损坏文件：拿坏文件做续传只会拼出更坏的结果
    for item in &report.problems {
        let _ = aicraft_core::repair::prepare_for_download(item);
    }

    let total = report.problems.len();
    let tx_for_progress = tx.clone();
    let progress_cb = move |p: aicraft_core::Progress| match p {
        aicraft_core::Progress::Start { .. } => {}
        aicraft_core::Progress::ItemDone {
            index,
            outcome,
            path,
            ..
        } => {
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("?")
                .to_string();
            let desc = match &outcome {
                aicraft_core::RepairOutcome::Downloaded { bytes } => {
                    format!("完成 {} KB", bytes / 1024)
                }
                aicraft_core::RepairOutcome::Skipped => "已存在".to_string(),
                aicraft_core::RepairOutcome::NoUrl => "无下载地址".to_string(),
                aicraft_core::RepairOutcome::Failed { message } => {
                    format!("失败: {}", message)
                }
            };
            let _ = tx_for_progress.send(TaskMsg::Log(format!("  {} {}", name, desc)));
            let _ = tx_for_progress.send(TaskMsg::Progress {
                done: index + 1,
                total,
                bytes: 0,
            });
        }
        aicraft_core::Progress::Bytes { total: bytes } => {
            let _ = tx_for_progress.send(TaskMsg::Progress {
                done: 0,
                total,
                bytes,
            });
        }
    };

    let config = aicraft_core::RepairConfig {
        concurrency,
        dry_run: false,
        mirror: *mirror,
        limit_kbps,
    };
    if let Some(kbps) = limit_kbps {
        send(format!(
            "下载限速 {}（总带宽，分给 {} 路并发）",
            aicraft_core::speed::describe(Some(kbps)),
            concurrency
        ));
    }
    let result = aicraft_core::repair_with_progress(&report.problems, &config, progress_cb);

    send(format!(
        "下载完成：成功 {}，跳过 {}，失败 {}，共 {:.1} MB",
        result.downloaded,
        result.skipped,
        result.failed,
        result.bytes as f64 / 1_048_576.0
    ));

    if result.failed > 0 {
        send("失败明细:".to_string());
        for r in &result.results {
            if let aicraft_core::RepairOutcome::Failed { message } = &r.outcome {
                send(format!("  {} — {}", r.item.path.display(), message));
            }
        }
        return Err(format!("{} 个文件下载失败", result.failed));
    }

    Ok(())
}

/// 登录成功后统一收尾：过完 Xbox → Minecraft 三跳、拿到档案。
///
/// 换 Xbox Live → 换 XSTS → 登录 Minecraft → 读档案这四步都是网络往返，
/// 加起来能有几秒；一声不吭的话界面就只剩一句「正在连接微软…」。
///
/// 登进来的号直接进账号列表：这两页的职责只是「把号登进来」，登完就
/// 出现在「已保存账户」里，管理动作（续期、删除、换皮肤）都在那张卡片里，
/// 这两页不再各摆一套按钮。
fn finish_login(
    http: &dyn auth::Http,
    tokens: &msa::MsaTokens,
    tx: &Sender<LoginMsg>,
) -> Result<aicraft_core::MinecraftAccount, String> {
    let account = auth::complete_login_with(http, tokens, |phase| {
        let _ = tx.send(LoginMsg::Phase(phase));
    })
    .map_err(describe_auth_error)?;

    let path = store::default_path();
    store::update(&path, |saved| {
        saved.upsert(StoredAccount::from_login(&account, tokens));
        Ok(())
    })
    .map_err(|e| format!("保存账号失败: {}", e))?;

    Ok(account)
}

/// 把登录错误翻成玩家能照做的话。技术细节仍保留在原文里，方便排查。
fn describe_auth_error(error: auth::AuthError) -> String {
    use auth::AuthErrorKind;

    let hint = match error.kind {
        AuthErrorKind::ClientNotPublic => {
            "请前往 Azure 应用 → 身份验证，勾选「允许公共客户端流」"
        }
        AuthErrorKind::NoXboxProfile => "请先访问 https://www.xbox.com 登录一次，创建 Xbox 档案",
        AuthErrorKind::NoXboxRegion => "需将微软账号的地区更改为支持 Xbox Live 的地区",
        AuthErrorKind::ChildAccount => "请让家长在 account.microsoft.com/family 中完成同意",
        AuthErrorKind::NotEntitled => {
            "此微软账号名下没有 Java 版：未在 minecraft.net 购买过，Game Pass 也可能已过期"
        }
        AuthErrorKind::GamePassNotActive => {
            "Game Pass 已在该账号上，但 Java 版授权尚未生效：请确认订阅中已勾选 Java 版，领取后可能需要等待数分钟"
        }
        AuthErrorKind::ProfileMissing => {
            "此账号拥有 Java 版，但尚未创建游戏档案：请前往 minecraft.net 或官方启动器登录一次并设置名称"
        }
        AuthErrorKind::AppNotApproved => {
            "Mojang 尚未批准此 Azure 应用调用 Minecraft 服务，审批通过前请使用离线模式（https://aka.ms/AppRegInfo）"
        }
        AuthErrorKind::MissingClientId => {
            "此构建未包含 Azure 应用 ID，无法使用正版登录；请使用包含 ID 的版本，或自行编译"
        }
        AuthErrorKind::Network => "请检查网络；启动器通过系统 curl 下载，代理需同步配置",
        AuthErrorKind::Timeout | AuthErrorKind::Expired => "本次授权超时，请重新点击登录",
        AuthErrorKind::Cancelled => "授权已在授权页被拒绝",
        _ => "",
    };

    if hint.is_empty() {
        error.to_string()
    } else {
        format!("{}（{}）", error, hint)
    }
}

/// 把一段用户输入变成能当文件名的样子。
///
/// Windows 不许这几个字符出现在文件名里，而整合包名字是玩家自己填的，
/// 里头出现「我的包/第一版」这种写法一点也不奇怪。清洗之后为空（比如
/// 只填了「///」）就退回调用方给的兜底名字。
fn sanitize_file_name(text: &str, fallback: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '-',
            c if (c as u32) < 0x20 => '-',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

/// PowerShell 单引号字符串里，单引号本身要写成两个。
#[cfg(windows)]
fn ps_quote(text: &str) -> String {
    text.replace('\'', "''")
}

/// 拼一段 WinForms 对话框脚本：先把输出编码钉成 UTF-8，再载入 Forms。
///
/// 不钉编码的话，中文路径会按控制台的默认代码页吐回来，变成一堆问号。
#[cfg(windows)]
fn dialog_script(body: &str) -> String {
    format!(
        "[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding $false\n\
         Add-Type -AssemblyName System.Windows.Forms\n\
         {body}"
    )
}

/// 目录存在才预选，免得对话框一开就报「路径不存在」。
#[cfg(windows)]
fn dialog_initial(field: &str, dir: &str) -> String {
    if dir.trim().is_empty() {
        return String::new();
    }
    let dir = ps_quote(dir);
    format!("if (Test-Path -LiteralPath '{dir}' -PathType Container) {{ $dlg.{field} = '{dir}' }}")
}

/// 点「确定」才把选中的东西写到 stdout；点取消就什么都不写，调用方据此判断。
#[cfg(windows)]
fn dialog_write(field: &str) -> String {
    format!(
        "if ($dlg.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {{ [Console]::Out.Write($dlg.{field}) }}"
    )
}

/// 跑一段 PowerShell 对话框脚本，把它在 stdout 上写出来的路径收回来。
///
/// 空 stdout 就是玩家点了取消。四个选择框（选目录 / 选整合包 / 选 Java /
/// 另存为）只在脚本正文和报错措辞上不同，启动、排错、解析全在这里做。
#[cfg(windows)]
fn run_dialog(script: &str, what: &str) -> Result<Option<PathBuf>, String> {
    use std::process::Stdio;

    // `spawn::silent` 已经带了 CREATE_NO_WINDOW，不用再补一次
    let output = aicraft_core::spawn::silent(aicraft_core::sysbin::powershell())
        .args(["-NoProfile", "-STA", "-Command", script])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("无法启动{}：{}", what, e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = stderr.trim();
        return Err(if stderr.is_empty() {
            format!("{}异常退出（代码 {:?}）", what, output.status.code())
        } else {
            format!("{}出错：{}", what, stderr)
        });
    }

    let picked = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if picked.is_empty() {
        Ok(None)
    } else {
        Ok(Some(PathBuf::from(picked)))
    }
}

/// 弹出系统自带的文件夹选择框，返回 Ok(Some(路径)) 表示选中、Ok(None) 表示取消。
///
/// 为什么不直接引一个对话框 crate：本机连 crates.io 都拉不到，仓库要能就地编译，
/// 而 egui 没有内置的原生文件对话框。借 PowerShell 的 `FolderBrowserDialog`
/// 来干活，和 core 里借系统 curl 干 TLS 是同一种取舍。
#[cfg(windows)]
fn pick_folder_blocking(initial: &str) -> Result<Option<PathBuf>, String> {
    let body = format!(
        "$dlg = New-Object System.Windows.Forms.FolderBrowserDialog\n\
         $dlg.Description = '选择 Minecraft 游戏目录'\n\
         $dlg.ShowNewFolderButton = $true\n\
         {}\n\
         {}",
        dialog_initial("SelectedPath", initial),
        dialog_write("SelectedPath"),
    );
    run_dialog(&dialog_script(&body), "文件夹选择框")
}

#[cfg(not(windows))]
fn pick_folder_blocking(_initial: &str) -> Result<Option<PathBuf>, String> {
    Err("系统文件夹选择框目前只在 Windows 上实现".to_string())
}

/// 挑一个整合包文件。
///
/// 过滤器和 `packui::looks_like_pack` 保持一致：`.mrpack` 与 `.zip`。
/// 别的格式（比如 CurseForge 的 `.zip` 我们其实读得了清单，但装不出正确的
/// 结果）不在这一版的范围里。
#[cfg(windows)]
fn pick_pack_blocking(initial_dir: &Path) -> Result<Option<PathBuf>, String> {
    let body = format!(
        "$dlg = New-Object System.Windows.Forms.OpenFileDialog\n\
         $dlg.Title = '选择整合包'\n\
         $dlg.Filter = '整合包 (*.mrpack;*.zip)|*.mrpack;*.zip|所有文件 (*.*)|*.*'\n\
         $dlg.CheckFileExists = $true\n\
         {}\n\
         {}",
        dialog_initial("InitialDirectory", &initial_dir.display().to_string()),
        dialog_write("FileName"),
    );
    run_dialog(&dialog_script(&body), "文件选择对话框")
}

#[cfg(not(windows))]
fn pick_pack_blocking(_initial_dir: &Path) -> Result<Option<PathBuf>, String> {
    Err("系统文件选择框目前只在 Windows 上实现".to_string())
}

/// 挑一张皮肤图。
///
/// 只放 PNG：官方只收 PNG，放别的进来服务器也会拒，不如在框里就挡住。
#[cfg(windows)]
fn pick_skin_blocking(initial_dir: &Path) -> Result<Option<PathBuf>, String> {
    let body = format!(
        "$dlg = New-Object System.Windows.Forms.OpenFileDialog
\
         $dlg.Title = '选择皮肤图（64×64 或 64×32 的 PNG）'
\
         $dlg.Filter = '皮肤 (*.png)|*.png|所有文件 (*.*)|*.*'
\
         $dlg.CheckFileExists = $true
\
         {}
\
         {}",
        dialog_initial("InitialDirectory", &initial_dir.display().to_string()),
        dialog_write("FileName"),
    );
    run_dialog(&dialog_script(&body), "文件选择对话框")
}

#[cfg(not(windows))]
fn pick_skin_blocking(_initial_dir: &Path) -> Result<Option<PathBuf>, String> {
    Err("系统文件选择框目前只在 Windows 上实现".to_string())
}

/// 挑一张背景图。
///
/// 格式清单跟 `wallpaper::decode` 背后那套解码器对齐：png / jpg / webp 够用了，
/// 放 gif 进来只会解出第一帧，不如在框里就不列。
#[cfg(windows)]
fn pick_image_blocking(initial_dir: &Path) -> Result<Option<PathBuf>, String> {
    let body = format!(
        "$dlg = New-Object System.Windows.Forms.OpenFileDialog\n\
         $dlg.Title = '选择背景图片'\n\
         $dlg.Filter = '图片 (*.png;*.jpg;*.jpeg;*.webp)|*.png;*.jpg;*.jpeg;*.webp|所有文件 (*.*)|*.*'\n\
         $dlg.CheckFileExists = $true\n\
         {}\n\
         {}",
        dialog_initial("InitialDirectory", &initial_dir.display().to_string()),
        dialog_write("FileName"),
    );
    run_dialog(&dialog_script(&body), "文件选择对话框")
}

#[cfg(not(windows))]
fn pick_image_blocking(_initial_dir: &Path) -> Result<Option<PathBuf>, String> {
    Err("系统文件选择框目前只在 Windows 上实现".to_string())
}

/// 挑一个 java / javaw 可执行文件。
///
/// 只认 `java.exe` / `javaw.exe`：这两个才是启动器能 exec 的东西。
/// 玩家手头的 JDK 目录里 `bin\` 下就这两个，让他进一级比记路径轻松。
#[cfg(windows)]
fn pick_java_blocking(initial_dir: &str) -> Result<Option<PathBuf>, String> {
    let body = format!(
        "$dlg = New-Object System.Windows.Forms.OpenFileDialog\n\
         $dlg.Title = '选择 Java 可执行文件（JDK 安装目录下的 bin\\javaw.exe）'\n\
         $dlg.Filter = 'Java 可执行文件 (java.exe;javaw.exe)|java.exe;javaw.exe|所有文件 (*.*)|*.*'\n\
         $dlg.CheckFileExists = $true\n\
         {}\n\
         {}",
        dialog_initial("InitialDirectory", initial_dir),
        dialog_write("FileName"),
    );
    run_dialog(&dialog_script(&body), "文件选择对话框")
}

#[cfg(not(windows))]
fn pick_java_blocking(_initial_dir: &str) -> Result<Option<PathBuf>, String> {
    Err("系统文件选择框目前只在 Windows 上实现".to_string())
}

/// 弹系统「另存为」对话框，让用户自己挑日志存哪。
///
/// 和选目录一样走 PowerShell + WinForms（没有额外依赖），对话框阻塞的
/// 是后台线程，所以调用方必须从 `std::thread::spawn` 里调。
#[cfg(windows)]
fn pick_save_blocking(
    initial_dir: &Path,
    file_name: &str,
    title: &str,
    filter: &str,
    default_ext: &str,
) -> Result<Option<PathBuf>, String> {
    let body = format!(
        "$dlg = New-Object System.Windows.Forms.SaveFileDialog\n\
         $dlg.Title = '{}'\n\
         $dlg.Filter = '{}'\n\
         $dlg.DefaultExt = '{}'\n\
         $dlg.AddExtension = $true\n\
         $dlg.OverwritePrompt = $true\n\
         $dlg.FileName = '{}'\n\
         {}\n\
         {}",
        ps_quote(title),
        ps_quote(filter),
        ps_quote(default_ext),
        ps_quote(file_name),
        dialog_initial("InitialDirectory", &initial_dir.display().to_string()),
        dialog_write("FileName"),
    );
    run_dialog(&dialog_script(&body), "保存对话框")
}

#[cfg(not(windows))]
fn pick_save_blocking(
    _initial_dir: &Path,
    _file_name: &str,
    _title: &str,
    _filter: &str,
    _default_ext: &str,
) -> Result<Option<PathBuf>, String> {
    Err("系统保存对话框目前只在 Windows 上实现".to_string())
}

fn default_game_dir() -> String {
    if let Some(appdata) = std::env::var_os("APPDATA") {
        let p = PathBuf::from(appdata).join(".minecraft");
        if p.is_dir() {
            return p.display().to_string();
        }
    }
    "E:\\Minecraft\\.minecraft".to_string()
}

/// 启动时用哪个游戏目录：设置里存过的优先，没存过才猜默认位置。
///
/// 之前这里直接调 `default_game_dir()`，导致用户在设置页选好的目录
/// 每次重启都被忘掉——目录没有跟着设置一起存，自然也就无从读回。
fn initial_game_dir(settings: &Settings) -> String {
    let saved = settings.game_dir.trim();
    if !saved.is_empty() {
        return saved.to_string();
    }
    default_game_dir()
}

/// 设置里记着的离线名字是不是被别人抄进来的。
///
/// 老版本登录正版/第三方时会顺手把账号名写进离线名字，于是离线页面上
/// 冒出一个玩家根本没填过的名字。离线名字应当只来自他自己在那张卡片里
/// 写的字，所以这种「和某个登录号同名」的值要认出来清掉；但要是他真把
/// 这个名字存成过离线号，那就是他自己写的，不能动。
fn stale_offline_name(name: &str, accounts: &[StoredAccount]) -> bool {
    let name = name.trim();
    if name.is_empty() {
        return false;
    }
    let copied_from_login = accounts
        .iter()
        .any(|a| !a.offline && a.name == name);
    let saved_as_offline = accounts.iter().any(|a| a.offline && a.name == name);
    copied_from_login && !saved_as_offline
}

/// 离线名字：存过就用存的，没存过就是空 —— 不替玩家编一个。
fn initial_username(settings: &Settings) -> String {
    settings.offline_name.trim().to_string()
}

/// 名字能不能存。只拦一件事：空的。名字是空的，游戏里就没有身份。
///
/// 格式不对不拦 —— 玩家想叫什么就叫什么，我们只负责提醒他可能遇到的麻烦。
fn offline_name_usable(name: &str) -> bool {
    !name.trim().is_empty()
}

/// 账号是哪一类：列表里那行小字与日志共用同一套说法。
/// 左侧导航的一级入口：一枚图标 + 一行文字。
///
/// 抽出来是因为导航有两层（一级六项、下面还有二级目录），
/// 每段一模一样的「点没点」没有必要各写一遍。
///
/// `highlight` 传进来是为了把这一行的位置报给那块会滑动的选中底；
/// 正在退场的那一层传 None —— 它报的坐标在屏幕外，会把底拽走。
fn nav_entry(
    ui: &mut egui::Ui,
    glyph: theme::NavGlyph,
    text: &str,
    selected: bool,
    highlight: Option<&theme::NavHighlight>,
) -> bool {
    let response = theme::nav_item_glyph(ui, glyph, text, selected);
    if let Some(highlight) = highlight {
        highlight.row(response.rect, selected);
    }
    let clicked = response.clicked();
    ui.add_space(2.0);
    clicked
}

fn account_kind(stored: &StoredAccount) -> &'static str {
    if stored.offline {
        "离线"
    } else if stored.is_third_party() {
        "第三方"
    } else {
        "微软"
    }
}

/// 界面上给玩家看的全称。
///
/// 日志里用短的那一版（「已移除第三方账号」读着顺），卡片和左栏是给眼睛看
/// 的，缩写留着会让人猜「第三方」到底指什么。
fn account_kind_title(stored: &StoredAccount) -> &'static str {
    if stored.offline {
        "离线账户"
    } else if stored.is_third_party() {
        "第三方账户"
    } else {
        "微软账户"
    }
}

/// 名字不像 Minecraft 玩家名时给一句提醒，但不阻止保存。
///
/// Minecraft 的玩家名只认 `[A-Za-z0-9_]`、3~16 个字符。离线名字不走 Mojang
/// 校验，写成什么样都能进单人游戏，但皮肤加载、部分服务器的白名单、命令里的
/// 选择器都可能认不出来 —— 所以只提醒，不强制改。
fn offline_name_warning(name: &str) -> Option<String> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    if name.chars().count() > 16 {
        return Some(format!(
            "{} 个字符，已超过 16 个字符。Minecraft 的玩家名最长为 16 个字符。",
            name.chars().count()
        ));
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Some(
            "Minecraft 的玩家名仅支持字母、数字与下划线。此名称仍可用于单人游戏，但皮肤、\
             部分服务器与命令可能无法识别。"
                .to_string(),
        );
    }
    None
}

/// 无边框窗口没有系统给的拖拽边，自己在四周铺一圈热区：
/// 指针靠近边缘时换缩放光标，按下就交给系统开始缩放。
fn handle_window_resize(ctx: &egui::Context) {
    if ctx.input(|i| i.viewport().maximized.unwrap_or(false)) {
        return;
    }
    let Some(pointer) = ctx.pointer_latest_pos() else {
        return;
    };
    // egui 0.37 把 screen_rect 改名成了 content_rect
    let screen = ctx.input(|i| i.content_rect());
    const EDGE: f32 = 7.0;

    let near_left = pointer.x <= screen.left() + EDGE;
    let near_right = pointer.x >= screen.right() - EDGE;
    let near_top = pointer.y <= screen.top() + EDGE;
    let near_bottom = pointer.y >= screen.bottom() - EDGE;

    use egui::viewport::ResizeDirection as Dir;
    let (cursor, direction) = match (near_left, near_right, near_top, near_bottom) {
        (true, _, true, _) => (egui::CursorIcon::ResizeNwSe, Dir::NorthWest),
        (_, true, true, _) => (egui::CursorIcon::ResizeNeSw, Dir::NorthEast),
        (true, _, _, true) => (egui::CursorIcon::ResizeNeSw, Dir::SouthWest),
        (_, true, _, true) => (egui::CursorIcon::ResizeNwSe, Dir::SouthEast),
        (true, _, _, _) => (egui::CursorIcon::ResizeHorizontal, Dir::West),
        (_, true, _, _) => (egui::CursorIcon::ResizeHorizontal, Dir::East),
        (_, _, true, _) => (egui::CursorIcon::ResizeVertical, Dir::North),
        (_, _, _, true) => (egui::CursorIcon::ResizeVertical, Dir::South),
        _ => return,
    };

    ctx.set_cursor_icon(cursor);
    if ctx.input(|i| i.pointer.primary_pressed()) {
        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(direction));
    }
}

/// App 自己的辅助方法（不属于 eframe::App trait）。
impl App {
    /// 自绘标题栏：左边是牌子，右边是账号状态与窗口按钮。
    /// 空白处可拖动窗口。
    fn title_bar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let bar_rect = ui.max_rect();
        let drag_id = ui.scope_id().with("titlebar-drag");

        // 先铺一整条拖拽热区；按钮在那之后加入，同一层里更靠上，
        // 点按钮时不会误触拖动。
        let drag = ui.interact(bar_rect, drag_id, egui::Sense::click_and_drag());
        if drag.drag_started() {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }

        ui.horizontal_centered(|ui| {
            // 标题的两个词都压在顶栏上：前半段用顶栏墨色（实心主题色时
            // 按对比度挑，白底透壁纸时退回正文色），后半段淡一档，靠透明度
            // 拉开层次 —— 换主题色或开关透明时这套对比度自动成立。
            ui.label(
                RichText::new("AICraft")
                    .size(13.5)
                    .strong()
                    .color(theme::titlebar_ink()),
            );
            // 后半段淡一档，用同一个墨色的半透明版本 —— 换主题时自动跟着变。
            let [r, g, b, _] = theme::titlebar_ink().to_array();
            ui.label(
                RichText::new("Launcher")
                    .size(13.5)
                    .strong()
                    .color(egui::Color32::from_rgba_unmultiplied(r, g, b, 190)),
            );

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // 从右往左：关闭、最小化
                if theme::window_button(ui, theme::WindowIcon::Close, true).clicked() {
                    aicraft_core::audit::action("标题栏：关闭启动器");
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                if theme::window_button(ui, theme::WindowIcon::Minimize, false).clicked() {
                    aicraft_core::audit::detail("标题栏：最小化");
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                }

                ui.add_space(12.0);

                // 账户入口：一个胶囊，点开就是一个整页的账户设置。
                // 没配置过就说「未配置」，不假装自己有个 Steve。
                //
                // 只在主页出现。进了账号页再看右上角那个名字是多余的：
                // 那一页左边已经写着「当前账户」，点开的又正是它自己。
                if !self.account_open {
                    let (label, muted) = match &self.account {
                        Some(account) => (account.username.clone(), false),
                        None => {
                            let name = self.username.trim();
                            if name.is_empty() {
                                ("未配置".to_string(), true)
                            } else {
                                (name.to_string(), false)
                            }
                        }
                    };
                    // 纹理要在这之前取好：闭包里还要调 `open_account`，
                    // 不能一边借着 `skin_tex` 一边改 `self`。
                    let avatar_skin = self
                        .account
                        .as_ref()
                        .and_then(|account| self.skin_tex.get(&account.uuid))
                        .cloned();
                    if theme::account_chip(ui, &label, muted, avatar_skin.as_ref()).clicked() {
                        aicraft_core::audit::action("右上角：打开账户");
                        self.open_account();
                    }
                }
            });
        });

        // 一条极细的分隔线，替代系统标题栏的下边框。
        // 顶栏现在是实心主题色，这道线要改成「压在主题色上的暗线」，
        // 用 BORDER 那种浅灰会亮成一道白边，跟下面的内容区对不上。
        ui.painter().hline(
            bar_rect.x_range(),
            bar_rect.bottom(),
            egui::Stroke::new(1.0, egui::Color32::from_black_alpha(28)),
        );
    }
}

impl eframe::App for App {
    // eframe 0.37 的 App trait 只要求实现 `ui`；
    // 需要每帧先跑的准备工作放在 `logic` 里（它是可选的）。
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {

        // 账户页的收场统一在这里落定：上一帧画完它之后才允许改状态，
        // 免得同一帧里父 Ui 的光标还停在底部，导航栏和中央面板量出零高度。
        if self.account_close_due {
            self.account_close_due = false;
            self.account_open = false;
            self.account_closing = false;
            self.login = None;
            // 主界面接着淡进来：上一帧账户页刚淡到看不见，这一帧若直接整块
            // 落位，等于把「弹一下」从退场挪到了出场。复用换页那条淡入，
            // 只是这一次连侧栏里的字一起淡 —— 它也是刚「重新出现」的那一块。
            self.fade_start = Some(theme::Clock::new());
            self.fade_whole = true;
            // 账户页左栏退场时已经收到 146 并淡出；主界面这一栏接着从 146
            // 把文字淡入，不再重播启动时那次从左沿滑入。
            self.side_nav.appear_after_account();
        }
        // 测速回来自动重画一次，设置页里的「正在测速…」才能变成实际结果
        if let Some(rx) = &self.mirror_probe_rx
            && matches!(
                rx.try_recv(),
                Ok(()) | Err(std::sync::mpsc::TryRecvError::Disconnected)
            ) {
                self.mirror_probe_rx = None;
                ctx.request_repaint();
            }
        // 无边框窗口没有系统给的拖拽边，自己处理贴边缩放
        handle_window_resize(ctx);

        self.poll(ctx.input(|i| i.time));
        self.poll_manifest();
        self.poll_upgrade_versions();
        self.poll_server();
        self.poll_mod_detail();
        self.poll_modrinth();
        self.poll_pack();
        self.poll_skins(ctx);
        self.kick_off_skins(ctx);
        // 账户页换过皮肤：那张 32×32 的小脸还是旧的，得放下重新取一次。
        if let Some(uuid) = self.wardrobe.poll(ctx) {
            self.skin_tex.remove(&uuid);
            self.skin_tried.remove(&uuid);
        }
        self.offline_skin.poll(ctx);
        self.offline_card_skin.poll(ctx);
        self.poll_mod_icons(ctx);
        self.kick_off_mod_icons(ctx);
        self.poll_mod_slugs(ctx);
        self.kick_off_mod_slugs(ctx);
        // 资源下载的队列：先收线程回来的话，再按上限放新的出去。
        self.poll_downloads();
        self.pump_downloads();
        // 模组下载（新任务窗口）：先收当前文件线程的消息，再派发下一份排队的文件。
        self.poll_mod_download(ctx.input(|i| i.time));
        self.pump_mod_downloads();
        // 扫完 Java 要立刻重画一次，不然「正在扫描…」会一直停在屏幕上
        // 等到下一次有别的重绘才消失。
        if self.java_scan.poll() {
            ctx.request_repaint();
        }
        // 游戏已经起来了、设置里又选了「关掉启动器」：在这儿发关闭命令。
        if self.close_after_launch {
            self.close_after_launch = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        // 启动中那张糊底：截图回来就磨、就传纹理。
        if let Some(view) = self.launch_view.as_mut() {
            view.veil.poll(ctx);
        }
        // 启动失败那张弹窗背后的糊底，同一套。
        if self.launch_issue.is_some() {
            self.issue_veil.poll(ctx);
        }
        // 管理页那些对话框（版本升级）背后的糊底，还是同一套。
        if let Some(state) = self.manage.as_mut()
            && let Some(draft) = state.upgrade.as_mut()
        {
            draft.veil.poll(ctx);
        }
        // 模组信息气泡也是：它只糊那一行以外的地方。
        if let Some(state) = self.manage.as_mut()
            && let Some(info) = state.mod_info.as_mut()
        {
            info.veil.poll(ctx);
        }
        // 进度卡片背后那层磨砂，还是同一套。
        self.frost.poll(ctx);
        // 背景图：先收上一次解好的，再看设置里那张要不要重解。
        self.poll_wallpaper(ctx);
        self.kick_off_wallpaper(ctx);
        self.poll_login();
        // 换色水花：截图回来了就装新色，圆每帧长大一圈；返回 true 表示还要接着画。
        let ripple_busy = self.ripple.poll(ctx);
        // 顶栏擦除：截图到手才把新样子灌进主题，之后每帧把还没擦到的那一截贴回去。
        let wipe_busy = self.wipe.poll(ctx);
        self.poll_refresh(ctx);
        self.poll_folder_pick();
        self.poll_server_folder();
        self.poll_java_pick();
        self.poll_export_pick();
        // 卡片上那颗「刷新中…」要转起来，一秒好几圈；等后台任务回来
        // 只要 120 毫秒看一眼就够。两者混在同一句里，转圈就成了每 120
        // 毫秒蹦一格的幻灯片 —— 跟水花那次是同一个坑。
        let refreshing = self.refresh_uuid.is_some();
        // 有后台任务、登录在等授权、或选择框开着时保持重绘
        let waiting = self.rx.is_some()
            || self.manifest_rx.is_some()
            // 清单在路上时，升级对话框里那颗转圈得一直转；不叫醒 egui，
            // 它会睡到清单回来那一刻，中间是一张静止的图。
            || (self.version_mgr.fetching && self.manage.is_some())
            || self.modrinth_rx.is_some()
            || self.upgrade_versions_rx.is_some()
            || self.detail_rx.is_some()
            || self.pack_rx.is_some()
            || self.java_scan.is_running()
            || self.login.as_ref().map(|l| l.busy).unwrap_or(false)
            || self.folder_rx.is_some()
            || self.server_folder_rx.is_some()
            || self.java_rx.is_some()
            || self.export_rx.is_some()
            || self.refresh_rx.is_some()
            || self.mirror_probe_rx.is_some()
            || self.wallpaper_rx.is_some()
            // 启动那几步节点要一个一个亮，得一直画
            || self.launch_view.is_some()
            // 卡片上转着圈等人回来，得一直画
            || self.wardrobe.busy()
            // 水花正在往外扩，一停就僵在那儿了
            || ripple_busy
            // 顶栏正在擦，同理
            || wipe_busy
            // 圈在转，每帧都要来
            || refreshing
            // 失败弹窗的糊底还在等截图回来 —— 等不到就卡在「什么都没有」
            || (self.launch_issue.is_some() && !self.issue_veil.ready())
            // 版本升级那张对话框也一样：截图回来之前它整个都还没画
            || self
                .manage
                .as_ref()
                .and_then(|state| state.upgrade.as_ref())
                .is_some_and(|draft| !draft.veil.ready())
            // 模组信息气泡同理：截图没回来之前它一格都还没画，不叫醒 egui
            // 就会停在「什么都没发生」上，直到下一次有别的输入。
            || self
                .manage
                .as_ref()
                .and_then(|state| state.mod_info.as_ref())
                .is_some_and(|info| !info.veil.ready())
            // 进度卡片背后的磨砂也一样：截图没回来卡片整个都还没画。
            || (self.busy.is_some() && !self.frost.ready())
            // 下载队列里有活：进度条要动、速度要刷新，一停就僵住了。
            || self.downloads.is_busy()
            // 模组检查/更新窗口还在（跑着、完成停留、或最小化成徽标）：
            // 进度、速度、停留计时都要持续重绘。
            || self.update_tasks.is_active();
        if waiting {
            match idle_repaint_gap(ripple_busy || wipe_busy || refreshing) {
                Some(gap) => ctx.request_repaint_after(gap),
                None => ctx.request_repaint(),
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let busy = self.busy.is_some();

        // 启动入场：侧栏、版本卡片、右下按钮三块一起弹出。
        // 进度在这一帧只算一次 —— 三块画在不同的 Panel 里，各自去读时间戳
        // 的话，第一块算完就把它清掉了，后面两块会当场跳到终点。
        self.intro_now = theme::intro_progress(&mut self.intro_at, self.settings.animate_ui, ui.ctx());

        // 背景图铺在最底下，之后各块半透明底色才压得住字。
        // 图没装好时这里什么都不画，界面跟没这功能时一样。
        if self.wallpaper.has_image() {
            let rect = ui.max_rect();
            self.wallpaper.paint(ui.painter(), rect);
        }

        // 自绘标题栏：系统栏被关掉了，拖动、最小化、关闭都在这里接。
        egui::Panel::top("titlebar")
            .exact_size(38.0)
            // 高度写死 38，下边缘不该有上下调整光标。
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::NONE
                    .fill(theme::panel_titlebar())
                    .inner_margin(egui::Margin::symmetric(12, 0)),
            )
            .show(ui, |ui| {
                self.title_bar(ui);
            });
        // 顶栏正在擦：把还没擦到的那一截旧顶栏贴回去（连字带按钮一起）。
        self.wipe.paint(ui.ctx());

        // 拖进来的文件当场接住：`dropped_files` 只在松手那一帧有值。
        for path in packui::dropped(ui.ctx()) {
            self.take_pack_file(path);
        }
        if let Some(instance) =
            packui::modal(ui.ctx(), &mut self.pack, Path::new(&self.game_dir), busy)
        {
            self.start_pack_import(instance);
        }

        self.show_wizard(ui.ctx(), busy);
        self.upgrade_done_modal(ui.ctx());
        self.delete_confirm_modal(ui.ctx(), self.busy.is_some());
        self.repair_confirm_modal(ui.ctx(), self.busy.is_some());
        self.reset_confirm_modal(ui.ctx(), self.busy.is_some());
        self.missing_parent_modal(ui.ctx(), self.busy.is_some());
        self.java_prompt_modal(ui.ctx(), self.busy.is_some());
        self.account_remove_modal(ui.ctx(), self.busy.is_some());
        self.launch_issue_modal(ui.ctx());
        self.replace_confirm_modal(ui.ctx(), self.busy.is_some());
        // 进度弹窗画在最后面（Foreground 层），压住正文但只占底部一条。
        // 队列卡片先画：它锚在中间偏下，装游戏那张要是也在，会压在上面。
        self.downloads_panel(ui.ctx());
        self.progress_panel(ui.ctx());
        // 启动那张盖满整屏：它自己会先抓一帧底图，所以放在正文之后。
        self.launch_modal(ui.ctx());

        // 「账户」页同样盖住标题栏以下的全部，包括主导航。
        // 它排在最前面：管理与账户不会同时开着，但先画谁决定了视觉层次。
        if self.account_open {
            self.account_page(ui, busy);
        }

        // 「管理」是一层盖住整个窗口（含左侧主导航）的视图：
        // 进来之后视线只在这一份实例上，返回才回到版本列表。
        if self.manage.is_some() {
            // 「更改游戏版本」的候选来自官方清单，跟「下载版本」页是同一份。
            // 那份清单平时只在进下载页时才拉，这里要单独要一次：没拿到就
            // 只能让玩家对着一个空列表发愣。
            if self
                .manage
                .as_ref()
                .is_some_and(|state| state.change_game.is_some() || state.upgrade.is_some())
                && !self.version_mgr.loaded
                && !self.version_mgr.fetching
            {
                self.start_fetch_manifest();
            }
            let mut state = self.manage.take().expect("上面刚判断过");
            // 清单还没到手时告诉对话框一声：空列表要分成「在取」和「取失败」两种脸色。
            let listing = self.version_mgr.fetching && !self.version_mgr.loaded;
            let action = manage::page(
                ui,
                &mut state,
                Path::new(&self.game_dir),
                &self.settings,
                &mut self.java_scan,
                &mut self.manage_icons,
                &self.version_mgr.entries,
                listing,
                busy,
            );
            self.manage = Some(state);
            if let Some(action) = action {
                self.handle_manage(action);
            }
            // 这一帧刚登记了要取的模组图标：下一帧 `logic` 才去挖 jar，
            // 得先把界面叫醒——列表静止时 egui 会直接睡，图标就永远是灰块。
            if self.manage_icons.has_pending() {
                ui.ctx().request_repaint();
            }
        }

        // 模组检查更新 / 更新下载的悬浮窗口（含左下角最小化徽标）：画在管理页
        // 全部内容之上。状态挂在 App 上，切分栏、甚至离开管理页都不重置。
        // 最小化徽标只占左栏以内：管理页传左栏当前宽度（178，入场动画期间 146→178），
        // 账户页 178，主界面 146；离开管理页后主界面左栏立刻按 146 算（只窄不宽）。
        let left_nav = match (&self.manage, self.account_open) {
            (Some(state), _) => manage::nav_width_now(state),
            (None, true) => ACCOUNT_NAV_W,
            (None, false) => NAV_WIDTH,
        };
        let task_action = match self.update_tasks.view_mut() {
            Some(view) => {
                update_task::draw(ui.ctx(), view, self.settings.animate_ui, left_nav)
            }
            None => None,
        };
        match task_action {
            Some(update_task::TaskAction::Close) => {
                self.update_tasks.close();
                // 窗口刚收起：立刻重画一帧，把页头按钮/提示更新出来。
                ui.ctx().request_repaint();
            }
            Some(update_task::TaskAction::Cancel) => {
                self.cancel_update_task();
                // 取消后 busy 已清空：马上重画，让「检查更新」等按钮恢复可点。
                ui.ctx().request_repaint();
            }
            None => {}
        }

        if self.manage.is_none() && !self.account_open {
            // 左侧导航：主页 / 版本管理 / 资源下载 / 设置。
            //
            // 「版本管理」不是可展开的分组，而是跳进它自己的二级目录：进了
            // 目录列表 / 版本列表 / 下载版本 任意一页，这一栏整体换成那三项，
            // 顶部一个「‹ 版本管理」回到一级。换层宽度不变：旧的一层在前半程
            // 淡出、新的一层在后半程淡入，不再左右推。
            //
            // 侧栏的动效分两种（见 [`SidebarMotion`]）：
            // - 弹出滑入：只在启动器启动那一次。整栏从左沿外面一路向右滑进来，
            //   与首页两块一起起跑；被管理页、账户页盖住后就不再重播。
            // - 被盖住后的重新出现：不滑入，宽度从上一块左栏的宽度收到 146，
            //   文字同步淡入（底板保持实心，淡的只是字与控件）。
            //
            // 底板**不能用 Panel 的 `fill`** —— 那一层是面板自己画的，
            // 不在我们的 `with_visual_transform` 范围里，会留在原地不动，
            // 变成「白底先出现、内容再滑进来」。所以 fill 给透明，
            // 底板在闭包里自己画一遍，跟内容一起被挪。
            //
            // 时钟在这里算而不是 `ui()` 开头：被盖住期间主界面不画，这里取到的
            // 进度只属于主界面真正露着的那几帧。
            let (nav_pop, nav_shape) =
                self.side_nav
                    .frame(self.settings.animate_ui, ui.ctx());
            // 淡入算一次给侧栏和正文共用：从账户页退回来时整块主界面
            // 一起浮上来，只让正文淡、侧栏「啪」地出现，看着像两截拼的。
            let fade = self.page_fade(ui.ctx());
            egui::Panel::left("nav")
                .exact_size(nav_shape.width)
                .resizable(false)
                .show_separator_line(false)
                .frame(
                    egui::Frame::NONE
                        .fill(egui::Color32::TRANSPARENT)
                        .inner_margin(egui::Margin::symmetric(NAV_MARGIN, 10)),
                )
                .show(ui, |ui| {
                    theme::intro_slide(ui, nav_pop, NAV_ENTER_FROM, |ui| {
                    // 底板必须**每帧**画，不能只在动画期间画 —— 动画一结束就不画，
                    // 侧栏会当场变成透明的（Frame 的 fill 已经交给这里了）。
                    // 画在这一层里，入场时它才跟内容一起被挪，不会「白底先出现、字再滑进来」。
                    let panel_rect =
                        ui.max_rect().expand2(egui::vec2(NAV_MARGIN as f32, 10.0));
                    ui.painter().rect_filled(panel_rect, 0.0, theme::panel());
                    // 底板画完再给内容乘不透明度：底板保持实心，宽度收窄的过程才看得清。
                    // 用 `multiply_opacity` 而不是 `set_opacity`：从账户页／管理页回来时
                    // 整块淡入（`fade_whole`）的系数要保留，两档淡入相乘。
                    // `set_opacity` 一族只乘颜色、不改 enabled／sense，淡入期间照样点得到。
                    let whole = if self.fade_whole {
                        fade.map_or(1.0, fade_alpha_at)
                    } else {
                        1.0
                    };
                    ui.multiply_opacity(whole * nav_shape.content_alpha);
                    // 一级那六项。
                    let in_versions = self.page.in_versions_group();
                    let in_resources = self.page.in_resources_group();
                    let in_more = self.page.in_more_group();
                    let progress = self.nav_switch(ui.ctx());
                    // 两层共用这一块地方，先量一次、之后不再变：
                    // 若每层各自去量 `ui.max_rect()`，第二层量到的已经
                    // 被第一层挪过的位置带偏，越换越偏。
                    let home = ui.max_rect();

                    // 那一块浅绿选中底整栏只有一块：先占个空槽，等两层都量完
                    // 再把它放到该在的那一行。换页时它会自己滑过去。
                    let highlight = theme::NavHighlight::begin(ui);

                    // 两层占同一块地方：旧的一层在前半程淡出、新的一层在后半程
                    // 淡入，任意时刻至多一层看得见，不会两行字叠在一处。
                    //
                    // 只有当前那一层把行位置报给那块底：完全淡出的那层不报，
                    // 免得选中的底被拽到不该在的那一行。
                    let settled = progress.clamp(0.0, 1.0);
                    theme::nav_layer(ui, home, false, progress, |ui| {
                        let entry = |ui: &mut egui::Ui,
                                     glyph: theme::NavGlyph,
                                     text: &str,
                                     selected: bool| {
                            let mark = if settled < 0.5 { Some(&highlight) } else { None };
                            nav_entry(ui, glyph, text, selected, mark)
                        };

                        if entry(ui, theme::NavGlyph::Home, "主页", self.page == Page::Home) {
                            aicraft_core::audit::detail("导航：切到「主页」");
                            self.page = Page::Home;
                        }

                        if entry(ui, theme::NavGlyph::Versions, "版本管理", in_versions) {
                            aicraft_core::audit::detail("导航：进入「版本管理」目录");
                            self.page = Page::Versions;
                        }

                        if entry(ui, theme::NavGlyph::Resources, "资源下载", in_resources) {
                            aicraft_core::audit::detail("导航：进入「资源下载」目录");
                            // 从侧栏点进来是一趟新的浏览：上一趟从管理页带过来的
                            // 来路到此为止，返回键恢复成回首页。
                            self.resources.came_from = None;
                            self.resources_detour.clear();
                            self.page = Page::Resources;
                            self.resources.switch_kind(ProjectKind::Mod);
                            if self.resources.needs_fetch() {
                                self.start_search_mods();
                            }
                        }

                        if entry(ui, theme::NavGlyph::Settings, "设置", self.page == Page::Settings) {
                            aicraft_core::audit::detail("导航：切到「设置」");
                            self.page = Page::Settings;
                        }

                        if entry(
                            ui,
                            theme::NavGlyph::Personalize,
                            "个性化",
                            self.page == Page::Personalize,
                        ) {
                            aicraft_core::audit::detail("导航：切到「个性化」");
                            self.page = Page::Personalize;
                        }

                        if entry(ui, theme::NavGlyph::More, "拓展功能", in_more) {
                            aicraft_core::audit::detail("导航：进入「拓展功能」目录");
                            self.open_servers();
                        }
                    });

                    // 二级目录：一个返回行 + 三项。两套共用一个画法。
                    // 「资源下载」那三项不是页面而是同一页的三种内容，
                    // 所以下标存进 `resources.kind` 而不是 `Page`。
                    theme::nav_layer(ui, home, true, progress, |ui| {
                        let mark = if settled >= 0.5 { Some(&highlight) } else { None };
                        // 二级项也一样：位置报给那块底，选中时它会滑过来。
                        let sub = |ui: &mut egui::Ui, text: &str, selected: bool| {
                            let response = theme::nav_item_sub(ui, text, selected);
                            if let Some(mark) = mark {
                                mark.row(response.rect, selected);
                            }
                            ui.add_space(2.0);
                            response.clicked()
                        };

                        if in_more {
                            if theme::nav_back(ui, "拓展功能").clicked() {
                                aicraft_core::audit::detail("导航：离开「拓展功能」目录");
                                self.page = Page::Home;
                            }
                            ui.add_space(6.0);
                            if sub(ui, "服务端管理", self.page == Page::Servers)
                                && self.page != Page::Servers
                            {
                                aicraft_core::audit::detail("导航：切到「服务端管理」");
                                self.open_servers();
                            }
                        } else if in_resources {
                            // 顶上这行返回键的落点看来路：从某一份实例的管理页点
                            // 「下载模组」跳过来的，退回去就该是那一份实例的管理页 ——
                            // 玩家刚才正在那儿看模组列表，回首页等于把这一趟丢了。
                            // 从侧栏正常进来的仍然回首页。
                            let back_text = self
                                .resources
                                .back_hint()
                                .unwrap_or_else(|| "资源下载".to_string());
                            if theme::nav_back(ui, &back_text).clicked() {
                                match self.resources.came_from.clone() {
                                    Some(instance) => {
                                        aicraft_core::audit::detail(format!(
                                            "导航：回到 {} 的管理页",
                                            instance
                                        ));
                                        // 来路只用一次：再点一次「资源下载」进来时，
                                        // 返回键该恢复成回首页。
                                        self.resources.came_from = None;
                                        let return_page = self.resources_detour.take();
                                        self.open_manage_back_to_mods(&instance, return_page);
                                    }
                                    None => {
                                        aicraft_core::audit::detail("导航：离开「资源下载」目录");
                                        self.resources_detour.clear();
                                        self.page = Page::Home;
                                    }
                                }
                            }
                            ui.add_space(6.0);
                            for kind in ProjectKind::ALL {
                                let picked = self.resources.kind == kind;
                                let clicked = sub(ui, kind.label(), picked);
                                if clicked && !picked {
                                    aicraft_core::audit::detail(format!(
                                        "导航：切到「{}」",
                                        kind.label()
                                    ));
                                    self.resources.switch_kind(kind);
                                    // 换了类别等于换了一整页内容：页头也重新落一次。
                                    self.head_drop_at = Some(theme::Clock::new());
                                    self.start_search_mods();
                                }
                            }
                        } else {
                            if theme::nav_back(ui, "版本管理").clicked() {
                                aicraft_core::audit::detail("导航：离开「版本管理」目录");
                                self.page = Page::Home;
                            }
                            ui.add_space(6.0);
                            for (page, text) in [
                                (Page::Dirs, "目录列表"),
                                (Page::Versions, "版本列表"),
                                (Page::Download, "下载版本"),
                            ] {
                                let clicked = sub(ui, text, self.page == page);
                                if clicked {
                                    aicraft_core::audit::detail(format!("导航：切到「{}」", text));
                                    // 「下载版本」还要顺手拉一次清单，走 open_versions
                                    if page == Page::Download {
                                        self.open_versions();
                                    } else {
                                        self.page = page;
                                    }
                                }
                            }
                        }
                    });

                    // 两层都排完了，才知道底该停在哪一行。选中底跟着当前那一层
                    // 一起淡入淡出：前半程陪旧层淡出，后半程随新层淡入并滑到新行。
                    let mark_alpha = theme::nav_layer_alpha(settled >= 0.5, progress);
                    ui.multiply_opacity(mark_alpha);
                    highlight.finish(
                        ui,
                        egui::Id::unique(egui::IdSalt::new("nav-highlight")),
                        self.settings.animate_ui,
                    );

                    // 两层占的是同一块地方，只占一次位，不重复推外层的游标。
                    ui.advance_cursor_after_rect(home);
                    // 闭合 `intro_slide` 那层作用域。
                    });
                });

            egui::CentralPanel::default()
                .frame(
                    // 底色只在这里填一次：窗口没有系统边框，Frame 的
                    // inner_margin 那圈也要有颜色，所以不能只靠正文里那句
                    // rect_filled。两处都填就会叠两层，背景图透不上来。
                    egui::Frame::NONE
                        .fill(theme::bg_bottom())
                        .inner_margin(egui::Margin::symmetric(22, 18)),
                )
                .show(ui, |ui| {
                    // 只做淡入：位移交给页头的横移，两处都动就成了
                    // 上下左右一起晃，反而看不清是换了页还是页面在抖。
                    if let Some(progress) = fade {
                        ui.set_opacity(fade_alpha_at(progress));
                    }
                    self.page_body(ui, busy);
                });
        }

        // 换色水花盖在正文之上：圆里是换色前的旧画面，圆外已经是新颜色。
        self.ripple.paint(ui.ctx());

        // 拖拽悬停的全屏提示画在最后：它要盖住正文、侧栏和标题栏，
        // 只留一圈虚线告诉玩家「松手就行」。
        packui::drop_overlay(ui.ctx());

        // 无系统边框，自己描一圈 1px 浅灰，免得白窗和浅色壁纸糊在一起
        let frame_rect = ui.max_rect();
        ui.painter().rect_stroke(
            frame_rect,
            0.0,
            egui::Stroke::new(1.0, theme::BORDER),
            egui::StrokeKind::Inside,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{
        account_kind, account_kind_title, byte_frac, download_row_columns, existing_file, fade_alpha_at, game_crash_dir, App,
        game_config_dir, game_log_dir, game_root_dir, game_run_dir, game_screens_dir,
        idle_repaint_gap,
        java_verdict,
        install_targets, isolate_on_install, launch_config_for, log_text, now_local,
        is_fullscreen_for, tune_jvm_for, offline_skin_applies, offline_skin_unsupported_log,
        offline_name_usable, stale_offline_name,
        offline_name_warning, page_after_manage_close, manage_return_page,
        restored_manage_origin, ResourcesDetour, stop_game, version_card_size,
        apply_verified,
        restart_entrance,
        download_via_task, mod_download_entry, mod_download_job, mod_download_notice,
        ModDownloadBoard, ModDownloadEntry, ModDownloadJob,
        after_game_flag, wait_for_game_window, window_size_for, JavaVerdict, Page,
    };
    use crate::theme;
    use crate::offline_skin_ui;
    use aicraft_core::auth::store::StoredAccount;
    use std::path::PathBuf;


    #[test]
    fn a_loader_never_takes_the_vanilla_name() {
        // 实例名默认就是官方版本号。要是照这个名把加载器装进去，
        // 原版那一百多个库会被换成加载器自己的几条，压平之后回不来。
        use aicraft_core::loader::LoaderKind;
        assert_eq!(
            App::loader_instance_name("26.4", "26.4", Some(LoaderKind::Fabric)),
            "26.4-Fabric"
        );
        assert_eq!(
            App::loader_instance_name("1.21", "1.21", Some(LoaderKind::Forge)),
            "1.21-Forge"
        );
        // 没选加载器：原版本来就该叫官方版本号，一个字都不改。
        assert_eq!(App::loader_instance_name("26.4", "26.4", None), "26.4");
        // 玩家自己起的名字照用。
        assert_eq!(
            App::loader_instance_name("26.4", "26.4-生存", Some(LoaderKind::Fabric)),
            "26.4-生存"
        );
    }

    #[test]
    fn only_the_watcher_says_this_is_a_returning_window() {
        // 玩家手点图标启动时命令行里没有这一句：那时候绝不能去翻上一局的
        // 旧账，否则玩完一局、下次正常打开启动器就会平白挨一张「游戏崩溃」。
        let manual = ["C:\\Games\\AICraftLauncher.exe"];
        assert!(!after_game_flag(manual.iter().map(|s| s.to_string())));
        let returning = ["C:\\Games\\AICraftLauncher.exe", super::AFTER_GAME_FLAG];
        assert!(after_game_flag(returning.iter().map(|s| s.to_string())));
        // 长的像的不算：写成 --after-game=1 之类的不该被当成同一个开关。
        let almost = ["--after-gamex"];
        assert!(!after_game_flag(almost.iter().map(|s| s.to_string())));
    }

    #[test]
    fn the_close_watcher_only_speaks_when_the_game_did_not_shut_down() {
        // 这个弹窗只有一处触发机会，判断错了就是每关一次游戏挨一记误报。
        // 正常退出必写「Stopping!」，所以那一句必须在脚本里当挡箭牌；
        // 而且必须**弹之前**就判断，不能弹完再看。
        let log = PathBuf::from(r"C:\Games\logs\latest.log");
        let script = super::crash_watcher_script(1234, &log);
        assert!(
            script.contains("'Stopping!'"),
            "没有这个挡箭牌，正常退出也会被当成崩溃：{script}"
        );
        let gate = script.find("Stopping!").expect("挡箭牌在");
        let box_it = script.find("MessageBox").expect("弹框在");
        assert!(gate < box_it, "要先判断再弹，别弹完才发现是正常退出");
        // 日志文件不在，也要弹：那正是「什么都没留下来」的那种突然退出。
        // 那时候不该还问「要现在打开日志吗」—— 文件根本不在。
        assert!(
            script.contains("游戏意外退出，且未留下日志"),
            "缺日志的那一句话要留着：{script}"
        );
        assert!(
            script.contains("$have -and $r -eq"),
            "只有文件真的在，才去开它：{script}"
        );

        // 日志路径得原样送到脚本里：玩家按「是」时要打开的正是这一份。
        assert!(script.contains(r"C:\Games\logs\latest.log"), "{script}");
        // 等着的是这一局的那个 pid，不是别的进程。
        assert!(script.contains("Wait-Process -Id 1234"), "{script}");
    }

    #[test]
    fn an_apostrophe_in_the_path_does_not_break_the_script() {
        // 单引号是 PowerShell 的字符串定界符。路径里带一个（比如中文名里
        // 常见的 O'Brien 式目录）就会把整段脚本劈开，看门狗当场报错退出 ——
        // 于是「崩溃了没人说话」这个毛病原封不动又回来了。
        let log = PathBuf::from("C:/Games/O'Brien/latest.log");
        let script = super::crash_watcher_script(7, &log);
        assert!(script.contains("O''Brien"), "单引号要写成两个：{script}");
        assert!(!script.contains("O'Brien"), "没转义的那一份不能留：{script}");
    }

    #[test]
    fn a_file_already_in_place_is_found_even_under_a_chinese_name() {
        // 我们自己落盘时会加 `[中文名]` 前缀，玩家也可能手动改过文件名：
        // 字面相等太窄，得走 same_mod 那一套。
        let dir = aicraft_core::testutil::fresh_dir("existing-file");
        let dest = dir.join("sodium-fabric-0.6.13.jar");
        assert!(existing_file(&dest).is_none(), "空目录里不该找到东西");

        std::fs::write(dir.join("[钠]sodium.jar"), b"x").unwrap();
        assert_eq!(
            existing_file(&dest).as_deref(),
            Some("[钠]sodium.jar"),
            "带中文名前缀的那一份也算同一个模组"
        );

        // 没下完的半截不是「已经装过」：拿它去问玩家要不要替换，只会让人
        // 在断网续传时看见一句莫名其妙的提示。
        let other = dir.join("iris.jar");
        std::fs::write(dir.join("iris.jar.part"), b"half").unwrap();
        assert!(existing_file(&other).is_none(), "半截文件不算已经装过");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_two_halves_of_a_queue_row_never_overlap() {
        // 右边那一串是右往左排的：宽度不够就从左边溢出去，压在文件名上。
        // 这里把两块的边界钉死，谁都不许越线。
        let text = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(560.0, 22.0));
        let (left, right) = download_row_columns(text);
        assert!(left.max.x <= right.min.x, "左边那块不该伸进右边");
        assert!(right.width() >= 260.0, "右边得装得下进度、速度和取消键");
        // 卡片再窄也得给名字留一点地方，不能把左边压成负数宽度。
        let narrow = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(200.0, 22.0));
        let (left, right) = download_row_columns(narrow);
        assert!(left.width() > 0.0, "窄卡片里名字也得有地方");
        assert!(right.min.x >= left.max.x, "窄卡片里两块同样不许叠");
    }

    #[test]
    fn a_single_file_progress_needs_a_real_total() {
        // 有总量：按字节走，并夹在 0..=1 之间（续传的数字偶尔会超过一点点）
        assert_eq!(byte_frac(0, Some(100)), Some(0.0));
        assert_eq!(byte_frac(50, Some(100)), Some(0.5));
        assert_eq!(byte_frac(200, Some(100)), Some(1.0));
        // 没有总量：返回 None，界面画不确定条，而不是假装 0%
        assert_eq!(byte_frac(50, None), None);
        assert_eq!(byte_frac(50, Some(0)), None);
    }

    #[test]
    fn the_version_card_never_grows_taller_for_a_longer_name() {
        // 换版本时卡片高度必须纹丝不动 —— 只有宽度跟着名字走。
        // 早先它是「宽 = 高」的正方形，名字一长整块就跟着长高，
        // 版面上一个静止的方块忽大忽小，很扎眼。
        let short = version_card_size(0.0);
        let long = version_card_size(400.0);
        assert_eq!(short.y, long.y, "名字变长不该让卡片变高");
        assert_eq!(short.y, super::VERSION_CARD_HEIGHT);
        assert!(long.x > short.x, "名字变长该让卡片变宽");
        // 名字再短也不能窄过最小宽度，否则「当前版本 + 齿轮」装不下。
        assert_eq!(short.x, super::VERSION_CARD_MIN_WIDTH);
    }

    #[test]
    fn leaving_the_manage_page_from_the_home_gear_goes_back_home() {
        // 从首页标题旁那颗齿轮进的管理页，退出去必须落回首页；
        // 否则侧栏会亮着「版本管理」，而玩家根本没去过那儿。
        assert!(matches!(page_after_manage_close(true), Some(Page::Home)));
    }

    #[test]
    fn leaving_the_manage_page_from_the_version_list_stays_put() {
        // 从版本列表点「管理」进来的，侧栏本来就停在版本列表上，别动它。
        assert!(page_after_manage_close(false).is_none());
    }

    /// 从管理页点「下载模组」绕去资源页之前，先按来路算好管理页关闭后的落点。
    #[test]
    fn a_mod_download_detour_remembers_the_page_under_the_manage_page() {
        // 从首页齿轮进来：落回首页，不能是资源页。
        assert!(manage_return_page(true, Page::Home) == Page::Home);
        assert!(manage_return_page(true, Page::Home) != Page::Resources);
        // 从版本列表/目录列表/下载页等进来的：保留进入管理页前的底层页。
        assert!(manage_return_page(false, Page::Versions) == Page::Versions);
        assert!(manage_return_page(false, Page::Dirs) == Page::Dirs);
        assert!(manage_return_page(false, Page::Download) == Page::Download);
    }

    /// 落点只对下一趟绕道有效：取走一次就没了；正常进资源页或直接开管理页要清掉。
    #[test]
    fn a_saved_detour_page_is_used_once_and_cleared_by_normal_navigation() {
        let mut detour = ResourcesDetour::default();
        assert!(detour.take().is_none(), "一开始没有待用落点");

        detour.remember(true, Page::Home);
        assert!(detour.take() == Some(Page::Home), "首页齿轮进来的落点是首页");
        assert!(detour.take().is_none(), "落点只用一次，取走后不该留着");

        detour.remember(false, Page::Versions);
        detour.clear(); // 侧栏正常进「资源下载」或直接打开管理页
        assert!(detour.take().is_none(), "清掉后旧落点不该泄漏");

        detour.remember(false, Page::Dirs);
        detour.remember(false, Page::Versions);
        assert!(detour.take() == Some(Page::Versions), "新一趟绕道覆盖旧落点");
    }

    /// 资源页返回重建管理页：没存过落点（调试口子）退回首页；
    /// 首页来的恢复成 from_home=true，版本列表/目录列表来的保持 from_home=false。
    #[test]
    fn restoring_the_manage_page_after_a_detour_recovers_the_origin() {
        assert!(restored_manage_origin(None) == (Page::Home, true));
        assert!(restored_manage_origin(Some(Page::Home)) == (Page::Home, true));
        assert!(restored_manage_origin(Some(Page::Versions)) == (Page::Versions, false));
        assert!(restored_manage_origin(Some(Page::Dirs)) == (Page::Dirs, false));
    }

    /// 绕道回来再关管理页的完整页号落点：主页→Home、版本列表→Versions、目录列表→Dirs。
    ///
    /// 模拟 `DownloadMods`（page 改成 Resources）→ 资源页返回（取落点重建管理页）
    /// → 管理页 Close（`page_after_manage_close(from_home)`，None 不改页号）。
    #[test]
    fn closing_the_manage_page_after_a_mod_download_detour_lands_on_the_saved_page() {
        for (from_home, underlying, expected) in [
            (true, Page::Home, Page::Home),
            (false, Page::Versions, Page::Versions),
            (false, Page::Dirs, Page::Dirs),
        ] {
            let mut detour = ResourcesDetour::default();
            detour.remember(from_home, underlying);
            // 离开管理页去下载模组：self.page 被改成 Resources。
            let mut page = Page::Resources;
            assert!(page == Page::Resources, "DownloadMods 先把页号带到资源页");
            // 资源页点返回：取走落点，重建管理页时恢复 page 与 from_home。
            let (return_page, restored_from_home) = restored_manage_origin(detour.take());
            page = return_page;
            // 管理页再点返回：leave_manage(page_after_manage_close(from_home))。
            if let Some(target) = page_after_manage_close(restored_from_home) {
                page = target;
            }
            assert!(page == expected, "绕道回来关管理页落点不对");
            assert!(detour.take().is_none(), "落点该已一次性用掉");
        }
    }

    /// 用户报的路径：主页齿轮→管理页模组列表→下载模组→返回管理页→再返回，
    /// 第二次返回必须直接回主页，不能还停在模组下载页。
    #[test]
    fn the_home_gear_mod_download_path_goes_home_on_the_second_back() {
        let mut detour = ResourcesDetour::default();
        // 从首页齿轮进管理页，再点「下载模组」。
        detour.remember(true, Page::Home);
        let mut page = Page::Resources; // DownloadMods 离开管理页后的页号
        assert!(page == Page::Resources, "DownloadMods 先把页号带到资源页");
        // 第一次返回：资源页回管理页模组列表，恢复底层页与 from_home。
        let (return_page, from_home) = restored_manage_origin(detour.take());
        page = return_page;
        assert!(page == Page::Home, "第一次返回后底层页该恢复成主页");
        assert!(from_home, "从首页齿轮来的，重建的管理页要记着 from_home=true");
        // 第二次返回：关闭管理页，直接回主页。
        if let Some(target) = page_after_manage_close(from_home) {
            page = target;
        }
        assert!(page == Page::Home, "第二次返回该直接回主页，而不是停在资源页");
    }

    /// 离开管理页时，整套进场时间戳必须一起归零 —— 漏掉哪一份，
    /// 那一层就会在返回时直接落位，和其余几层对不上。
    ///
    /// 不能只测 `fade_start`：这条 bug 的本质正是「只重设了一部分」，
    /// 一份一份点名才拦得住下次再加一层时忘了接。
    #[test]
    fn leaving_a_covered_page_restarts_every_entrance_layer() {
        let mut fade = None;
        let mut head = None;
        let mut rows = None;
        let mut dirs = None;
        let mut settings = None;
        let mut personalize = None;
        let mut versions = None;
        restart_entrance(
            &mut fade,
            &mut head,
            &mut rows,
            &mut dirs,
            &mut settings,
            &mut personalize,
            &mut versions,
        );
        assert!(fade.is_some(), "整页淡入没重播");
        assert!(head.is_some(), "页头落位没重播");
        assert!(rows.is_some(), "版本列表的逐行进场没重播");
        assert!(dirs.is_some(), "目录列表的逐行进场没重播");
        assert!(settings.is_some(), "设置页的逐项进场没重播");
        assert!(personalize.is_some(), "个性化页的逐项进场没重播");
        assert!(versions.is_some(), "下载版本清单的逐行进场没重播");
    }

    /// 归零之后必须真的从头播：刚起跑那一刻进度是 0，不是接着旧进度走。
    #[test]
    fn a_restarted_entrance_begins_at_the_very_start() {
        let mut fade = None;
        let mut head = None;
        let mut rows = None;
        let mut dirs = None;
        let mut settings = None;
        let mut personalize = None;
        let mut versions = None;
        restart_entrance(
            &mut fade,
            &mut head,
            &mut rows,
            &mut dirs,
            &mut settings,
            &mut personalize,
            &mut versions,
        );
        // 刚建的时钟还没推进过：这一刻的进度就是 0。
        assert_eq!(fade.map(|c| c.elapsed()), Some(0.0), "淡入没有从头开始");
        assert_eq!(head.map(|c| c.elapsed()), Some(0.0), "页头没有从头开始");
        assert_eq!(rows.map(|c| c.elapsed()), Some(0.0), "列表没有从头开始");
    }

    /// 侧栏进场的方向是「从左往右」：起步整栏藏在窗口左沿外面，一路向右，终点精确归位。
    #[test]
    fn the_sidebar_enters_from_the_left_and_travels_right() {
        let from = super::NAV_ENTER_FROM;
        // 起点往左整整一个栏宽：整条正好在窗口左沿之外，才不是「从右往左」。
        assert_eq!(from.x, -super::NAV_WIDTH, "侧栏起点该在最终位置左边一整个栏宽");
        assert_eq!(from.y, 0.0, "侧栏只左右走，不该上下晃");
        let start = theme::intro_offset(0.0, from);
        assert!(
            (start.x - (-super::NAV_WIDTH)).abs() < 1e-4,
            "起步帧该贴在左侧外面：{start:?}"
        );
        // 一路向右、不回头。
        let mut prev = start.x;
        for step in 1..=20 {
            let now = theme::intro_offset(step as f32 / 20.0, from).x;
            assert!(now > prev, "第 {step} 步没有继续往右：{prev} -> {now}");
            prev = now;
        }
        // 落位那一帧必须精确归零，否则侧栏永远差一点没贴回原位。
        assert_eq!(theme::intro_offset(1.0, from).x, 0.0);
    }

    /// 把 `intro_slide` 真画一遍：起步帧画出来的那块在左侧偏移处，中途在两者之间。
    ///
    /// 只测 `intro_offset` 的算术不够 —— 调用点万一传错了起点向量、或者
    /// 忘了把进度交给它，算术那几条照样是绿的。这里走的是侧栏真实走的那条路：
    /// `theme::intro_slide(ui, progress, NAV_ENTER_FROM, …)`。
    #[test]
    fn the_sidebar_is_painted_to_the_left_on_its_first_frame() {
        let ctx = egui::Context::default();
        let marker = egui::Color32::from_rgb(0xAA, 0x55, 0xEE);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 600.0));
        let painted_at = |progress: Option<f32>| -> egui::Rect {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    theme::intro_slide(ui, progress, super::NAV_ENTER_FROM, |ui| {
                        let here = egui::Rect::from_min_size(
                            egui::pos2(20.0, 40.0),
                            egui::vec2(100.0, 30.0),
                        );
                        ui.painter().rect_filled(here, 0.0, marker);
                    });
                },
            );
            out.textures_delta.clear();
            fn find(
                shape: &egui::epaint::Shape,
                marker: egui::Color32,
                out: &mut Option<egui::Rect>,
            ) {
                match shape {
                    egui::epaint::Shape::Rect(r) if r.fill == marker => *out = Some(r.rect),
                    egui::epaint::Shape::Vec(items) => {
                        for item in items {
                            find(item, marker, out);
                        }
                    }
                    _ => {}
                }
            }
            let mut found = None;
            for shape in &out.shapes {
                find(&shape.shape, marker, &mut found);
            }
            found.expect("该画出那块标记矩形")
        };
        let settled = painted_at(None);
        let start = painted_at(Some(0.0));
        let half = painted_at(Some(0.5));
        assert!(
            (settled.left() - 20.0).abs() < 0.5,
            "动画关着／播完该画在正常位置：{settled:?}"
        );
        assert!(
            (settled.left() - start.left() - super::NAV_WIDTH).abs() < 0.5,
            "起步帧该往左偏一整个栏宽：正常 {settled:?}，起步 {start:?}"
        );
        assert!(
            half.left() > start.left() && half.left() < settled.left(),
            "中途该在起点和终点之间：{start:?} → {half:?} → {settled:?}"
        );
    }

    /// 弹出滑入只在启动器启动那一次：被整页盖住后作废；从管理页返回、
    /// 关闭账户页之后都只走「宽度收到 146 + 文字淡入」，不再从左沿外滑入。
    #[test]
    fn the_sidebar_pop_is_only_played_at_startup_and_not_after_being_covered() {
        let ctx = egui::Context::default();
        let settled = theme::NavShape::new(super::NAV_WIDTH, 1.0);
        let mut nav = super::SidebarMotion::at_startup();
        // 启动第一帧：弹出滑入在播（进度 0），形态已是站定的 146 + 完全可见。
        let (pop, shape) = nav.frame(true, &ctx);
        assert_eq!(pop, Some(0.0), "启动时侧栏该在从左沿外滑入");
        assert_eq!(shape, settled, "启动不靠宽度过渡，宽度已是 146");
        assert_eq!(
            theme::intro_offset(pop.expect("启动第一帧该在滑入"), super::NAV_ENTER_FROM).x,
            -super::NAV_WIDTH,
            "起步帧整栏该在窗口左沿外"
        );
        // 被管理页 / 账户页整页盖住：弹出滑入作废（哪怕启动那 0.9 秒还没播完）。
        nav.cover();
        let (pop, _) = nav.frame(true, &ctx);
        assert!(pop.is_none(), "被盖住后启动滑入必须作废，不能回来接着播");

        // 从管理页返回：不滑入；宽度从 178 收到 146、文字从透明淡入。
        nav.return_from(super::ACCOUNT_NAV_W);
        let (pop, first) = nav.frame(true, &ctx);
        assert!(pop.is_none(), "从管理页返回不该再从左沿外滑入");
        assert_eq!(
            first,
            theme::NavShape::new(super::ACCOUNT_NAV_W, 0.0),
            "返回第一帧该是上一块左栏的 178 宽、文字完全透明，底色保持实心"
        );
        // 中途被打断：从当时管理页左栏的宽度接着收，不从 178 重起。
        nav.cover();
        nav.return_from(160.0);
        let (pop, first) = nav.frame(true, &ctx);
        assert!(pop.is_none());
        assert_eq!(first, theme::NavShape::new(160.0, 0.0));

        // 账户页收完：账户左栏已经收到 146 并淡出，主界面这一栏只把文字淡入。
        nav.cover();
        nav.appear_after_account();
        let (pop, first) = nav.frame(true, &ctx);
        assert!(pop.is_none(), "关闭账户页后不该重播滑入");
        assert_eq!(
            first,
            theme::NavShape::new(super::NAV_WIDTH, 0.0),
            "账户页收完后主界面导航该从 146 宽、文字透明起步"
        );

        // 关掉动画：不管处于哪一步都一帧到站定态，滑入也不播。
        let mut muted = super::SidebarMotion::at_startup();
        let (pop, shape) = muted.frame(false, &ctx);
        assert!(pop.is_none(), "关掉动画时启动滑入不播");
        assert_eq!(shape, settled);
        muted.cover();
        muted.return_from(super::ACCOUNT_NAV_W);
        let (pop, shape) = muted.frame(false, &ctx);
        assert!(pop.is_none());
        assert_eq!(shape, settled, "关掉动画时宽度与文字一帧到位");
    }

    /// 账户页左栏：进页 146→178、文字淡入；退场 178→146、文字淡出，
    /// 收完才登记关闭；进页中途被叫回从当前形态接着收；关动画一帧到终态。
    #[test]
    fn the_account_sidebar_grows_and_fades_in_then_narrows_and_fades_out() {
        let ctx = egui::Context::default();
        let narrow = theme::NavShape::new(super::NAV_WIDTH, 0.0);
        let wide = theme::NavShape::new(super::ACCOUNT_NAV_W, 1.0);

        // 进页：146、文字透明 → 178、文字完全可见。
        let mut enter = theme::NavTween::starting(narrow, wide);
        let (first, done) = super::account_nav_step(&mut enter, false, true, &ctx);
        assert_eq!(first, narrow, "进账户页第一帧该是 146 宽、文字透明");
        assert!(!done, "进页途中不能登记关闭");
        enter = theme::NavTween::at(narrow, wide, theme::NAV_WIDTH_SECS / 2.0);
        let (mid, done) = super::account_nav_step(&mut enter, false, true, &ctx);
        assert!(mid.width > super::NAV_WIDTH && mid.width < super::ACCOUNT_NAV_W);
        assert!(mid.content_alpha > 0.0 && mid.content_alpha < 1.0);
        assert!(!done);
        enter = theme::NavTween::at(narrow, wide, theme::NAV_WIDTH_SECS + 0.05);
        let (end, done) = super::account_nav_step(&mut enter, false, true, &ctx);
        assert_eq!(end, wide, "进页演完该是 178、文字完全可见");
        assert!(!done, "进页演完不登记关闭");
        assert!(!enter.running());

        // 退场：178、完全可见 → 146、文字完全透明；收完才 done。
        let mut leave = theme::NavTween::starting(wide, narrow);
        let (first, done) = super::account_nav_step(&mut leave, true, true, &ctx);
        assert_eq!(first, wide, "点返回第一帧该还是 178、完全可见");
        assert!(!done, "退场第一帧不能就收起来");
        leave = theme::NavTween::at(wide, narrow, theme::NAV_WIDTH_SECS / 2.0);
        let (mid, done) = super::account_nav_step(&mut leave, true, true, &ctx);
        assert!(
            mid.width > super::NAV_WIDTH && mid.width < super::ACCOUNT_NAV_W,
            "退场半程宽度该在 146 与 178 之间：{}",
            mid.width
        );
        assert!(mid.content_alpha > 0.0 && mid.content_alpha < 1.0);
        assert!(!done);
        leave = theme::NavTween::at(wide, narrow, theme::NAV_WIDTH_SECS + 0.05);
        let (end, done) = super::account_nav_step(&mut leave, true, true, &ctx);
        assert_eq!(end, narrow, "演完该收到主界面宽度 146、文字完全透明");
        assert!(done, "退场收完该登记关闭账户页");

        // 进页中途被叫回：从当前形态接着收，不会先跳回 178。
        let mut interrupted = theme::NavTween::at(narrow, wide, theme::NAV_WIDTH_SECS / 2.0);
        let held = interrupted.current();
        assert!(held.width > super::NAV_WIDTH && held.width < super::ACCOUNT_NAV_W);
        interrupted.start(held, narrow);
        let (first, done) = super::account_nav_step(&mut interrupted, true, true, &ctx);
        assert_eq!(first, held, "进页中途被叫回该从当前形态接着收");
        assert!(!done);

        // 关掉动画：一帧到终态并登记收完。
        let mut instant = theme::NavTween::starting(wide, narrow);
        let (shape, done) = super::account_nav_step(&mut instant, true, false, &ctx);
        assert_eq!(shape, narrow, "关掉动画时退场一帧到 146、文字透明");
        assert!(done);
        assert!(!instant.running());
    }

    #[test]
    fn waiting_for_a_window_gives_up_as_soon_as_it_is_cancelled() {
        // 按了取消就不该再起一个 PowerShell 傻等三分钟。
        // 这里故意用一个不存在的 pid：真要跑起来它也会很快 exit 2，
        // 但正确实现根本走不到那一步。
        let token = aicraft_core::cancel::CancelToken::new();
        token.cancel();
        let started = std::time::Instant::now();
        assert!(!wait_for_game_window(999_999, &token));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "取消之后应当立刻返回"
        );
    }

    #[test]
    fn stopping_a_running_game_ends_it() {
        // 玩家在「拉起游戏进程…」这一步按取消时，进程是活的：
        // 收手之后它必须真的没了，否则过十几秒照样开出游戏窗口。
        let mut child = std::process::Command::new(aicraft_core::sysbin::system32_exe("cmd"))
            .args(["/C", "ping -n 30 127.0.0.1 > nul"])
            .spawn()
            .expect("应当能起 cmd");
        assert!(matches!(child.try_wait(), Ok(None)), "先确认它还活着");
        stop_game(&mut child);
        assert!(
            matches!(child.try_wait(), Ok(Some(_))),
            "停完之后进程应当已经结束"
        );
    }

    #[test]
    fn stopping_a_game_that_already_quit_is_harmless() {
        // 第 6 步取消时进程可能已经自己退了（读模组阶段崩掉之类的）。
        // 对着尸体再补一刀不该报错，也不该把「已取消」变成「启动失败」。
        let mut child = std::process::Command::new("cmd.exe")
            .args(["/C", "exit 0"])
            .spawn()
            .expect("应当能起 cmd");
        // 等它退干净，`try_wait` 才拿得到 Some。
        for _ in 0..50 {
            if matches!(child.try_wait(), Ok(Some(_))) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        stop_game(&mut child);
    }

    #[test]
    fn a_fade_starts_clear_and_ends_solid() {
        // 起点必须完全透明、终点必须完全不透明，否则换页那一下会闪。
        assert_eq!(fade_alpha_at(0.0), 0.0);
        assert_eq!(fade_alpha_at(1.0), 1.0);
    }

    #[test]
    fn a_fade_only_ever_gets_more_opaque() {
        let mut previous = fade_alpha_at(0.0);
        for step in 1..=20 {
            let here = fade_alpha_at(step as f32 / 20.0);
            assert!(here >= previous, "第 {} 步反而变淡了：{} < {}", step, here, previous);
            previous = here;
        }
    }

    #[test]
    fn a_fade_runs_ahead_of_a_straight_line() {
        // 前半程就走过大半，才是「浮上来」而不是匀速拉幕。
        assert!(fade_alpha_at(0.5) > 0.5);
    }

    #[test]
    fn a_fade_forgives_a_progress_outside_the_range() {
        // 计时偶尔会超出一点点（帧间隔抖），不该画成负数或过曝。
        assert_eq!(fade_alpha_at(-0.3), 0.0);
        assert_eq!(fade_alpha_at(1.4), 1.0);
    }

    #[test]
    fn an_animation_asks_for_the_very_next_frame() {
        // 这里曾经只有「等 120ms 再看一眼」一条路，动画被一起塞了进去：
        // 480ms 的水花只摊到四帧，看着像幻灯片。放动画时必须立刻要帧。
        assert_eq!(idle_repaint_gap(true), None);
    }

    #[test]
    fn waiting_for_a_background_task_can_poll_slowly() {
        // 反过来也要钉住：没有动画的时候不该把 CPU 占成满帧刷新。
        assert_eq!(idle_repaint_gap(false), Some(std::time::Duration::from_millis(120)));
    }

    /// 导航换层只认「同一组」，不是按页判：版本管理那三页算一层。
    #[test]
    fn each_group_of_pages_gets_its_own_layer() {
        assert_eq!(Page::Home.nav_group(), 0);
        assert_eq!(Page::Settings.nav_group(), 0);
        for page in [Page::Dirs, Page::Versions, Page::Download] {
            assert_eq!(page.nav_group(), 1, "这一页该归到版本管理那层");
        }
        assert_eq!(Page::Resources.nav_group(), 2);
        assert_eq!(Page::Servers.nav_group(), 3);
    }

    #[test]
    fn every_row_waits_for_the_one_above_it() {
        // 错峰的意思就是「后面的行起步更晚」：同一时刻，序号大的那一行
        // 进度必须更小（或者还没开始）。
        for step in 0..12 {
            let elapsed = 0.05 * step as f32;
            let mut previous = 1.0f32;
            for index in 0..12 {
                let here = theme::row_reveal_at(index, elapsed).unwrap_or(1.0);
                assert!(
                    here <= previous + f32::EPSILON,
                    "第 {} 行跑到了第 {} 行前面：{} > {}",
                    index,
                    index - 1,
                    here,
                    previous
                );
                previous = here;
            }
        }
    }

    #[test]
    fn the_first_row_starts_the_moment_the_list_appears() {
        // 第一行不排队：列表一出来它就该开始进场，否则会有一下空白。
        assert_eq!(theme::row_reveal_at(0, 0.0), Some(0.0));
    }

    #[test]
    fn a_row_that_is_done_stops_being_animated() {
        // 播完要返回 None —— 调用方靠它走「普通画法」的捷径。
        assert_eq!(theme::row_reveal_at(0, theme::ROW_REVEAL_SECS), None);
        assert_eq!(theme::row_reveal_at(0, 10.0), None);
        // 后面的行排队更久，但最终也会结束。
        assert!(theme::row_reveal_at(3, theme::ROW_REVEAL_SECS).is_some());
        assert_eq!(theme::row_reveal_at(3, 10.0), None);
    }

    #[test]
    fn the_stagger_stops_growing_after_a_while() {
        // 序号超过上限之后共用同一个起始时刻：不然长列表底部要等太久。
        let cap = theme::ROW_REVEAL_STAGGER_CAP;
        let at_cap = theme::row_reveal_at(cap, 0.0);
        let beyond = theme::row_reveal_at(cap + 20, 0.0);
        assert_eq!(at_cap, beyond);
    }

    #[test]
    fn a_row_starts_below_and_lands_exactly_in_place() {
        // 起点是整段位移，终点必须是 0：停在别的值上，行就永远偏一点。
        assert_eq!(theme::row_reveal_rise(0.0), theme::ROW_REVEAL_RISE_PX);
        assert_eq!(theme::row_reveal_rise(1.0), 0.0);
        // 超出范围的进度夹回去，不要算出「沉得更深」或「冲过头」。
        assert_eq!(theme::row_reveal_rise(-0.5), theme::ROW_REVEAL_RISE_PX);
        assert_eq!(theme::row_reveal_rise(1.5), 0.0);
    }

    #[test]
    fn the_rise_starts_fast_and_eases_in() {
        // 用户要的手感：刚出来快、接近位置时慢。看两件事——
        // 一路只减不增；前四分之一走过的路程，比后四分之一多得多。
        let mut previous = theme::row_reveal_rise(0.0);
        for step in 1..=40 {
            let here = theme::row_reveal_rise(step as f32 / 40.0);
            assert!(here <= previous, "第 {} 步反而往下掉：{} > {}", step, here, previous);
            previous = here;
        }
        let start = theme::ROW_REVEAL_RISE_PX;
        let first_quarter = start - theme::row_reveal_rise(0.25);
        let last_quarter = theme::row_reveal_rise(0.75) - theme::row_reveal_rise(1.0);
        assert!(
            first_quarter > last_quarter * 4.0,
            "开头不够快：前四分之一走了 {}，后四分之一走了 {}",
            first_quarter,
            last_quarter
        );
    }

    #[test]
    fn every_account_says_what_kind_it_is() {
        let offline = StoredAccount::offline("星星");
        assert_eq!(account_kind(&offline), "离线");
        assert_eq!(account_kind_title(&offline), "离线账户");
        let mut third = StoredAccount::offline("星星");
        third.offline = false;
        third.api_root = Some("https://littleskin.cn/api/yggdrasil".to_string());
        assert_eq!(account_kind(&third), "第三方");
        assert_eq!(account_kind_title(&third), "第三方账户");
        let mut microsoft = StoredAccount::offline("星星");
        microsoft.offline = false;
        microsoft.api_root = None;
        assert_eq!(account_kind(&microsoft), "微软");
        assert_eq!(account_kind_title(&microsoft), "微软账户");
    }

    #[test]
    fn an_offline_name_copied_from_a_login_is_not_kept() {
        let mut microsoft = StoredAccount::offline("TKZC208");
        microsoft.offline = false;
        // 登录时被抄进来的名字：列表里只有这个登录号，没人存过离线号。
        assert!(stale_offline_name("TKZC208", &[microsoft.clone()]));
        // 玩家自己写过的离线名字，登录号碰巧同名，也得留着。
        let saved_offline = StoredAccount::offline("TKZC208");
        assert!(!stale_offline_name("TKZC208", &[microsoft, saved_offline]));
        // 没名字、或者压根对不上任何账号：都不是要清的那一类。
        assert!(!stale_offline_name("  ", &[]));
        assert!(!stale_offline_name("Steve", &[]));
    }

    #[test]
    fn auto_mode_leaves_the_window_to_the_game() {
        let settings = aicraft_core::settings::Settings::default();
        let own = aicraft_core::instancecfg::InstanceConfig::default();
        assert_eq!(window_size_for(&own, &settings), (None, None));
    }

    #[test]
    fn a_fixed_size_is_handed_over_verbatim() {
        let settings = aicraft_core::settings::Settings {
            window_mode: aicraft_core::WindowMode::Fixed,
            window_width: 1600,
            window_height: 900,
            ..aicraft_core::settings::Settings::default()
        };
        let own = aicraft_core::instancecfg::InstanceConfig::default();
        assert_eq!(window_size_for(&own, &settings), (Some(1600), Some(900)));
    }

    #[test]
    fn fullscreen_asks_for_no_size_at_all() {
        let settings = aicraft_core::settings::Settings {
            window_mode: aicraft_core::WindowMode::Fullscreen,
            ..aicraft_core::settings::Settings::default()
        };
        let own = aicraft_core::instancecfg::InstanceConfig::default();
        // 全屏走 --fullscreen 那一支；再传一对 --width/--height 只会让游戏
        // 退出全屏时恢复成一个奇怪的窗口尺寸。
        assert_eq!(window_size_for(&own, &settings), (None, None));
        assert!(is_fullscreen_for(&own, &settings));
    }

    #[test]
    fn an_instance_window_beats_the_global_one() {
        let settings = aicraft_core::settings::Settings {
            window_mode: aicraft_core::WindowMode::Fixed,
            window_width: 1280,
            window_height: 720,
            ..aicraft_core::settings::Settings::default()
        };
        let own = aicraft_core::instancecfg::InstanceConfig {
            follow_global: false,
            window_mode: aicraft_core::WindowMode::Fixed,
            window_width: 2560,
            window_height: 1440,
            ..aicraft_core::instancecfg::InstanceConfig::default()
        };
        assert_eq!(window_size_for(&own, &settings), (Some(2560), Some(1440)));
        // 全局全屏、实例指定尺寸时，实例说了算：不该再塞 --fullscreen。
        let settings = aicraft_core::settings::Settings {
            window_mode: aicraft_core::WindowMode::Fullscreen,
            ..aicraft_core::settings::Settings::default()
        };
        assert!(!is_fullscreen_for(&own, &settings));
    }

    #[test]
    fn following_the_global_settings_ignores_the_instance_window() {
        let settings = aicraft_core::settings::Settings {
            window_mode: aicraft_core::WindowMode::Fixed,
            window_width: 1920,
            window_height: 1080,
            ..aicraft_core::settings::Settings::default()
        };
        let own = aicraft_core::instancecfg::InstanceConfig {
            follow_global: true,
            window_mode: aicraft_core::WindowMode::Fullscreen,
            window_width: 800,
            window_height: 600,
            ..aicraft_core::instancecfg::InstanceConfig::default()
        };
        assert_eq!(window_size_for(&own, &settings), (Some(1920), Some(1080)));
        assert!(!is_fullscreen_for(&own, &settings));
    }

    #[test]
    fn the_tuning_switch_follows_the_same_rule_as_the_window() {
        let settings = aicraft_core::settings::Settings::default();
        // 默认两边都开着
        assert!(tune_jvm_for(
            &aicraft_core::instancecfg::InstanceConfig::default(),
            &settings
        ));
        let own = aicraft_core::instancecfg::InstanceConfig {
            follow_global: false,
            tune_jvm: false,
            ..aicraft_core::instancecfg::InstanceConfig::default()
        };
        assert!(!tune_jvm_for(&own, &settings));
        // 跟着全局时，实例自己关着也不算数
        let own = aicraft_core::instancecfg::InstanceConfig {
            follow_global: true,
            tune_jvm: false,
            ..aicraft_core::instancecfg::InstanceConfig::default()
        };
        assert!(tune_jvm_for(&own, &settings));
    }

    #[test]
    fn global_settings_win_while_the_instance_follows_them() {
        let settings = aicraft_core::settings::Settings {
            auto_memory: false,
            max_memory_mb: 6144,
            jvm_args: "-XX:+UseG1GC".to_string(),
            java_path: Some(PathBuf::from(r"C:\Java\jdk-21\bin\javaw.exe")),
            ..aicraft_core::settings::Settings::default()
        };
        // 自己那一套填得再花哨，只要勾着「沿用全局」就一律不算数。
        let own = aicraft_core::instancecfg::InstanceConfig {
            follow_global: true,
            auto_memory: false,
            max_memory_mb: 512,
            jvm_args: "-Xss1m".to_string(),
            java_path: None,
            // 实例这一套全是「噪音」：跟着全局时一项都不该生效
            tune_jvm: false,
            window_mode: aicraft_core::WindowMode::Fixed,
            window_width: 800,
            window_height: 600,
            from_pack: false,
        };
        let (memory, args, java) = launch_config_for(&own, &settings);
        assert_eq!(memory, 6144);
        assert_eq!(args, vec!["-XX:+UseG1GC"]);
        assert_eq!(java, settings.java_path);
    }

    #[test]
    fn an_instance_with_its_own_settings_uses_them() {
        let settings = aicraft_core::settings::Settings {
            auto_memory: false,
            max_memory_mb: 6144,
            jvm_args: "-XX:+UseG1GC".to_string(),
            java_path: Some(PathBuf::from(r"C:\Java\jdk-21\bin\javaw.exe")),
            ..aicraft_core::settings::Settings::default()
        };
        let own = aicraft_core::instancecfg::InstanceConfig {
            follow_global: false,
            auto_memory: false,
            max_memory_mb: 8192,
            jvm_args: "-Xss1m -XX:+UseZGC".to_string(),
            java_path: Some(PathBuf::from(r"C:\Java\jdk-25\bin\javaw.exe")),
            tune_jvm: false,
            window_mode: aicraft_core::WindowMode::Fixed,
            window_width: 2560,
            window_height: 1440,
            from_pack: false,
        };
        let (memory, args, java) = launch_config_for(&own, &settings);
        assert_eq!(memory, 8192);
        assert_eq!(args, vec!["-Xss1m", "-XX:+UseZGC"]);
        assert_eq!(
            java,
            Some(PathBuf::from(r"C:\Java\jdk-25\bin\javaw.exe"))
        );
    }

    #[test]
    fn the_same_major_is_the_only_quiet_case() {
        assert_eq!(java_verdict(21, Some(21)), JavaVerdict::Match);
    }

    #[test]
    fn an_older_java_is_named_as_older() {
        // 这是真起不来的那种：字节码进不去更老的虚拟机。
        assert_eq!(java_verdict(21, Some(17)), JavaVerdict::Older);
    }

    #[test]
    fn a_newer_java_still_asks_but_is_not_called_broken() {
        // 更高能跑，但模组/反射容易在这里翻车，所以还是要问一句。
        assert_eq!(java_verdict(17, Some(21)), JavaVerdict::Newer);
    }

    #[test]
    fn a_java_that_will_not_say_its_version_counts_as_unknown() {
        assert_eq!(java_verdict(21, None), JavaVerdict::Unknown);
    }

    #[test]
    fn only_an_empty_offline_name_is_refused() {
        assert!(!offline_name_usable(""));
        assert!(!offline_name_usable("   "));
        assert!(offline_name_usable("Steve"));
        assert!(offline_name_usable("苦力怕爱好者"));
    }

    #[test]
    fn unusual_names_get_a_warning_instead_of_a_refusal() {
        // 标准格式：不啰嗦
        assert_eq!(offline_name_warning("Steve"), None);
        assert_eq!(offline_name_warning("Steve_123"), None);
        assert_eq!(offline_name_warning(""), None);

        // 非 ASCII：提醒，但仍然可以存
        let chinese = offline_name_warning("苦力怕爱好者").expect("中文名应该给提醒");
        assert!(chinese.contains("字母、数字与下划线"));
        assert!(offline_name_usable("苦力怕爱好者"));

        // 太长：提醒里带上实际长度
        let long = offline_name_warning(&"a".repeat(17)).expect("超长应该给提醒");
        assert!(long.contains("17"));
        assert!(long.contains("16"));
    }

    #[test]
    fn local_stamp_is_sortable() {
        let (stamp, pretty) = now_local();
        assert_eq!(stamp.len(), 15, "{}", stamp);
        assert_eq!(&stamp[8..9], "-");
        assert_eq!(pretty.len(), 19, "{}", pretty);
        assert_eq!(&pretty[4..5], "-");
    }

    #[test]
    fn log_text_carries_header_and_every_entry() {
        let settings = aicraft_core::settings::Settings::default();
        let text = log_text(&[], &settings, "E:\\game", Some("1.20.1"));
        assert!(text.starts_with("AICraft Launcher 日志\n"));
        assert!(text.contains("游戏目录: E:\\game"));
        assert!(text.contains("当前版本: 1.20.1"));
        assert!(text.contains("----- 日志 -----"));
        // 空日志也要有交代，别只留一个光秃秃的分节标题
        assert!(text.contains("(空)"));

        // 未选版本时也写得出来
        let text = log_text(&[], &settings, "E:\\game", None);
        assert!(text.contains("当前版本: (未选择)"));
    }

    #[test]
    fn isolated_instances_read_logs_from_their_own_folder() {
        let tmp = aicraft_core::testutil::fresh_dir("ui-logs");
        let game = tmp.join("game");
        std::fs::create_dir_all(game.join("versions").join("26.3-生存").join("logs")).unwrap();
        let run = game_run_dir(&game, "26.3-生存", true);
        assert_eq!(run, game.join("versions").join("26.3-生存"));
        assert_eq!(game_log_dir(&run), Some(run.join("logs")));
        // 隔离实例的崩溃报告只认自己那一份
        assert_eq!(game_crash_dir(&run), None);
    }

    #[test]
    fn shared_instances_read_logs_from_the_game_root() {
        let tmp = aicraft_core::testutil::fresh_dir("ui-logs-shared");
        let game = tmp.join("game");
        std::fs::create_dir_all(game.join("logs")).unwrap();
        let run = game_run_dir(&game, "1.20.1", false);
        assert_eq!(run, game);
        assert_eq!(game_log_dir(&run), Some(game.join("logs")));
    }

    #[test]
    fn crash_reports_are_looked_for_in_both_places() {
        let tmp = aicraft_core::testutil::fresh_dir("ui-crash");
        let run = tmp.to_path_buf();
        // 新版：crash-reports/ 里有报告
        std::fs::create_dir_all(run.join("crash-reports")).unwrap();
        assert_eq!(game_crash_dir(&run), Some(run.join("crash-reports")));
        std::fs::write(
            run.join("crash-reports")
                .join("crash-2026-10-30_21.55.12-client.txt"),
            "boom",
        )
        .unwrap();
        assert_eq!(game_crash_dir(&run), Some(run.join("crash-reports")));

        // 老版本：直接扔在游戏根目录，这时要优先认出根目录
        let old = tmp.join("old");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("crash-2013-01-01_00.00.00-client.txt"), "boom").unwrap();
        assert_eq!(game_crash_dir(&old), Some(old.clone()));

        // 别的 txt 不算崩溃报告
        let clean = tmp.join("clean");
        std::fs::create_dir_all(&clean).unwrap();
        std::fs::write(clean.join("options.txt"), "fov:70").unwrap();
        assert_eq!(game_crash_dir(&clean), None);
    }

    #[test]
    fn a_missing_game_folder_has_no_logs() {
        let tmp = aicraft_core::testutil::fresh_dir("ui-logs-missing");
        let run = tmp.join("nowhere");
        assert_eq!(game_log_dir(&run), None);
        assert_eq!(game_crash_dir(&run), None);
    }

    #[test]
    fn the_extra_browse_folders_follow_the_instance_mode() {
        // 三项目录都挂在 `game_run_dir` 算出来的游戏目录底下：隔离实例是
        // `versions/<名字>`，共享模式是 `.minecraft` 根。界面那边只拿
        // `State::root`，不该再自己拼一遍路径。
        let tmp = aicraft_core::testutil::fresh_dir("ui-extra-folders-mode");
        let game = tmp.join("game");

        let isolated = game.join("versions").join("26.3-生存");
        for sub in ["config", "screenshots"] {
            std::fs::create_dir_all(isolated.join(sub)).unwrap();
        }
        let run = game_run_dir(&game, "26.3-生存", true);
        assert_eq!(game_root_dir(&run), Some(isolated.clone()));
        assert_eq!(game_config_dir(&run), Some(isolated.join("config")));
        assert_eq!(game_screens_dir(&run), Some(isolated.join("screenshots")));

        let shared = game_run_dir(&game, "1.20.1", false);
        assert_eq!(shared, game);
        for sub in ["config", "screenshots"] {
            std::fs::create_dir_all(game.join(sub)).unwrap();
        }
        assert_eq!(game_root_dir(&shared), Some(game.clone()));
        assert_eq!(game_config_dir(&shared), Some(game.join("config")));
        assert_eq!(game_screens_dir(&shared), Some(game.join("screenshots")));
    }

    #[test]
    fn a_missing_browse_folder_is_not_created() {
        // 「浏览更多」只是个入口：目录不在时返回 None（界面上那一行灰着），
        // 而且绝不能为了让人点一下就在玩家盘上凭空建出 `config/`。
        let tmp = aicraft_core::testutil::fresh_dir("ui-extra-folders-missing");
        let run = tmp.join("nowhere");
        std::fs::create_dir_all(&run).unwrap();
        assert_eq!(game_config_dir(&run), None);
        assert_eq!(game_screens_dir(&run), None);
        assert!(!run.join("config").exists(), "查一下目录不该把它建出来");
        assert!(!run.join("screenshots").exists(), "查一下目录不该把它建出来");

        // 同名的是个普通文件也一样：那种路径交给资源管理器只会弹「找不到」。
        std::fs::write(run.join("config"), "x").unwrap();
        std::fs::write(run.join("screenshots"), "x").unwrap();
        assert_eq!(game_config_dir(&run), None);
        assert_eq!(game_screens_dir(&run), None);
        // 游戏目录本身不在时同样没有入口。
        assert_eq!(game_root_dir(&tmp.join("gone")), None);
    }

    #[test]
    fn a_freshly_installed_version_is_isolated_when_the_switch_is_on() {
        let tmp = aicraft_core::testutil::fresh_dir("ui-isolate-install");
        let game = tmp.join("game");
        std::fs::create_dir_all(game.join("versions").join("1.20.1")).unwrap();
        // 刚装好：目录里没有 options.txt / saves 这些用户数据
        assert_eq!(
            aicraft_core::detect_mode(&game, "1.20.1"),
            aicraft_core::InstanceMode::Shared
        );
        let created = isolate_on_install(&game, "1.20.1", true);
        assert!(!created.is_empty());
        assert_eq!(
            aicraft_core::detect_mode(&game, "1.20.1"),
            aicraft_core::InstanceMode::Isolated
        );
        // 再调一次不重复建，也不报错
        assert!(isolate_on_install(&game, "1.20.1", true).is_empty());
    }

    #[test]
    fn a_name_that_is_not_on_disk_does_not_get_a_folder() {
        let tmp = aicraft_core::testutil::fresh_dir("ui-isolate-ghost");
        let game = tmp.join("game");
        std::fs::create_dir_all(&game).unwrap();
        // 版本压根没装：开关开着也不该凭空造一个空目录出来
        assert!(isolate_on_install(&game, "1.21.1", true).is_empty());
        assert!(!game.join("versions").join("1.21.1").exists());
    }

    #[test]
    fn the_switch_being_off_leaves_the_version_shared() {
        let tmp = aicraft_core::testutil::fresh_dir("ui-isolate-off");
        let game = tmp.join("game");
        std::fs::create_dir_all(game.join("versions").join("1.20.1")).unwrap();
        assert!(isolate_on_install(&game, "1.20.1", false).is_empty());
        assert_eq!(
            aicraft_core::detect_mode(&game, "1.20.1"),
            aicraft_core::InstanceMode::Shared
        );
    }

    #[test]
    fn both_installed_names_are_known_after_the_base_step() {
        // 带加载器的安装：原版那一步先发 Installed（这时 installing 还挂着
        // 玩家起的名字），加载器那一步再发一次。两次都要认出两个名字。
        let created = vec!["1.20.1".to_string()];
        let installing = "1.20.1-Fabric".to_string();
        assert_eq!(
            install_targets(&created, Some(&installing)),
            vec!["1.20.1".to_string(), "1.20.1-Fabric".to_string()]
        );
        // 同一个名字来两遍只留一次（不装加载器时原版与实例是同一个）
        assert_eq!(
            install_targets(&created, Some(&"1.20.1".to_string())),
            vec!["1.20.1".to_string()]
        );
        // 空名字不该被当成版本去建目录
        assert!(install_targets(&[" ".to_string()], None).is_empty());
    }

    #[test]
    fn offline_skin_properties_apply_only_to_configured_offline_accounts_on_supported_versions() {
        use aicraft_core::launch::Account;
        let dir = aicraft_core::testutil::fresh_dir("ui-offline-skin-applies");
        let account = Account::offline("SkinTester");
        let png = aicraft_core::skin::DEFAULT_SKINS[15].png;
        let config = aicraft_core::offline_skin::SkinConfig {
            source: aicraft_core::offline_skin::Source::Steve,
            official_name: String::new(),
            variant: aicraft_core::skinservice::Variant::Classic,
        };
        // 没保存过皮肤：任何版本都不注入。
        assert!(!offline_skin_applies(&account, "1.19.2", &dir));
        aicraft_core::offline_skin::save(&dir, &account.uuid, &config, png).unwrap();
        assert!(offline_skin_applies(&account, "1.16.5", &dir));
        assert!(offline_skin_applies(&account, "1.19.2", &dir));
        assert!(offline_skin_applies(&account, "1.20.2", &dir));
        assert!(offline_skin_applies(&account, "26.3", &dir));
        assert!(!offline_skin_applies(&account, "1.15.2", &dir));
        assert!(!offline_skin_applies(&account, "1.12.2", &dir));

        // 正版（msa）与第三方（mojang + api_root）即便 UUID 碰巧存着皮肤也不注入。
        let msa = Account {
            username: account.username.clone(),
            uuid: account.uuid.clone(),
            access_token: "msa-token".to_string(),
            user_type: "msa".to_string(),
            demo: false,
            api_root: None,
        };
        assert!(!offline_skin_applies(&msa, "1.19.2", &dir));
        let third = Account {
            user_type: "mojang".to_string(),
            api_root: Some("https://example.invalid/api/yggdrasil".to_string()),
            ..msa.clone()
        };
        assert!(!offline_skin_applies(&third, "1.19.2", &dir));

        // 只存了配置、贴图丢了：不注入。
        std::fs::remove_file(aicraft_core::offline_skin::png_path(&dir, &account.uuid)).unwrap();
        assert!(!offline_skin_applies(&account, "1.19.2", &dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn offline_skin_version_hint_and_log_share_the_core_wording() {
        // 面板提示与不受支持日志都从 core 的同一个常量取版本范围；界面只写简洁的「1.16+」。
        let range = aicraft_core::offline_skin::SUPPORTED_VERSIONS;
        assert_eq!(range, "1.16+");
        let hint = offline_skin_ui::hint_text();
        assert_eq!(
            hint,
            "离线皮肤仅自己可见，支持 1.16+ 版本；其余版本仍显示原版默认皮肤。"
        );
        assert_eq!(
            hint,
            format!("离线皮肤仅自己可见，支持 {} 版本；其余版本仍显示原版默认皮肤。", range)
        );
        let log = offline_skin_unsupported_log("1.15.2");
        assert_eq!(
            log,
            "离线皮肤：版本 1.15.2 不受支持（仅支持 1.16+），本次使用原版默认皮肤"
        );
        assert_eq!(
            log,
            format!(
                "离线皮肤：版本 1.15.2 不受支持（仅支持 {}），本次使用原版默认皮肤",
                range
            )
        );
        for text in [&hint, &log] {
            assert!(text.contains("1.16+"), "文案应写 1.16+：{}", text);
            // 不再逐段列举，也不再用旧的「26.x」「及以上」口径。
            for old in ["1.21.8", "1.21.9", "26.2", "26.3", "26.x", "及以上"] {
                assert!(!text.contains(old), "文案不应再出现 {}：{}", old, text);
            }
            assert!(!text.contains('!') && !text.contains('！'), "文案不用感叹号：{}", text);
        }
        // 文案很短，但支持范围不变：1.16 / 1.21.8 / 1.21.9 / 26.2 / 26.3 都受支持，
        // 1.15.2 与认不出的版本号不受支持（日志只在版本确实不受支持时出现）。
        for version in ["1.16", "1.21.8", "1.21.9", "26.2", "26.3"] {
            assert!(
                aicraft_core::offline_skin::api_hosts_for(version).is_some(),
                "{} 应受支持",
                version
            );
        }
        assert!(aicraft_core::offline_skin::api_hosts_for("1.15.2").is_none());
        assert!(aicraft_core::offline_skin::api_hosts_for("latest").is_none());
    }

    #[test]
    fn a_clean_verify_result_raises_the_manage_page_toast_only_for_the_open_instance() {
        let tmp = aicraft_core::testutil::fresh_dir("main-verified-toast");
        let mut state = crate::manage::State::new(&tmp, "26.4");
        let mut prompt: Option<(String, usize)> = None;
        assert!(
            apply_verified(&mut prompt, Some(&mut state), "26.4", 0),
            "当前实例全部完整应走成功提示"
        );
        assert!(prompt.is_none(), "全部完整不该弹原来的确认框");
        assert!(state.verify_toast.is_some(), "管理页应收到一条待显示的提示");
        // 另一份实例的结果：不弹成功提示，也不碰眼前这份实例的提示。
        assert!(!apply_verified(&mut prompt, Some(&mut state), "26.5", 0));
        assert!(prompt.is_none());
        assert!(state.verify_toast.is_some());
        // 已经退出管理页：成功结果没人接，也不该在别处残留。
        assert!(!apply_verified(&mut prompt, None, "26.4", 0));
        assert!(prompt.is_none());
    }

    #[test]
    fn a_failed_verify_still_raises_the_original_prompt_and_clears_an_old_success_toast() {
        let tmp = aicraft_core::testutil::fresh_dir("main-verified-prompt");
        let mut state = crate::manage::State::new(&tmp, "26.4");
        let mut prompt: Option<(String, usize)> = None;
        assert!(apply_verified(&mut prompt, Some(&mut state), "26.4", 0));
        assert!(state.verify_toast.is_some());
        assert!(
            !apply_verified(&mut prompt, Some(&mut state), "26.4", 3),
            "有问题不该走成功提示"
        );
        assert_eq!(
            prompt.as_ref().map(|(v, n)| (v.as_str(), *n)),
            Some(("26.4", 3)),
            "失败应弹原来的确认框"
        );
        assert!(state.verify_toast.is_none(), "失败确认框出现时不该还挂着「资源完整」的提示");
        // 没有管理页时失败照常走原确认框。
        let mut prompt = None;
        assert!(!apply_verified(&mut prompt, None, "26.4", 1));
        assert_eq!(prompt.as_ref().map(|(v, n)| (v.as_str(), *n)), Some(("26.4", 1)));
    }

    // ———————————— 模组下载改走统一任务窗口（TaskKind::Download） ————————————

    fn sample_mod_file(url: &str, name: &str, size: Option<u64>) -> aicraft_core::modrinth::ModFile {
        aicraft_core::modrinth::ModFile {
            version_number: "1.0".into(),
            url: url.into(),
            filename: name.into(),
            sha1: None,
            size,
        }
    }

    #[test]
    fn only_mod_downloads_move_to_the_task_window_and_the_rest_stay_in_the_queue() {
        use aicraft_core::modrinth::ProjectKind;
        assert!(download_via_task(ProjectKind::Mod), "模组改走「模组下载」任务窗口");
        for kind in [
            ProjectKind::ResourcePack,
            ProjectKind::Shader,
            ProjectKind::Datapack,
            ProjectKind::Modpack,
        ] {
            assert!(!download_via_task(kind), "{kind:?} 继续走旧队列与旧面板");
        }
    }

    #[test]
    fn a_new_mod_download_joins_a_running_task_and_is_refused_during_other_tasks() {
        use crate::update_task::TaskKind;
        use ModDownloadEntry::{Append, Blocked, Start};
        assert_eq!(mod_download_entry(None, false), Start, "没有任务：开一轮新的下载任务");
        assert_eq!(
            mod_download_entry(Some(TaskKind::Download), true),
            Append,
            "下载运行中：并进同一任务排队"
        );
        assert_eq!(
            mod_download_entry(Some(TaskKind::Download), false),
            Start,
            "旧的下载已在完成停留：视为新任务（先收起旧的）"
        );
        assert_eq!(
            mod_download_entry(Some(TaskKind::Check), true),
            Blocked,
            "检查更新活跃：不覆盖、不合并"
        );
        assert_eq!(
            mod_download_entry(Some(TaskKind::Update), true),
            Blocked,
            "更新下载活跃：不覆盖、不合并"
        );
        assert_eq!(
            mod_download_entry(Some(TaskKind::Update), false),
            Blocked,
            "更新完成停留中也不抢窗口"
        );
    }

    #[test]
    fn mod_download_jobs_keep_the_titled_name_size_and_replace_parameters() {
        use aicraft_core::modrinth::{ModFile, ProjectKind};
        let file = ModFile {
            version_number: "0.6.13".into(),
            url: "https://cdn.example/sodium.jar".into(),
            filename: "sodium-fabric-0.6.13.jar".into(),
            sha1: Some("abc".into()),
            size: Some(4096),
        };
        let old = PathBuf::from(r"E:\mc\mods\sodium.jar");
        let want = crate::queue::Request::new(file, ProjectKind::Mod)
            .into_instance("26.3-Fabric")
            .titled(Some("钠".into()))
            .replacing_file(&old);
        let (task_file, job) = mod_download_job(&want, 2).expect("模组有安装目标");
        assert_eq!(
            task_file.filename, "[钠]sodium-fabric-0.6.13.jar",
            "窗口里显示带中文前缀的落盘文件名"
        );
        assert_eq!(task_file.total_bytes, Some(4096), "进度按文件大小算");
        assert_eq!(job.index, 2, "作业带着任务视图里的行序号");
        assert_eq!(job.filename, task_file.filename);
        assert_eq!(job.target, "26.3-Fabric");
        assert_eq!(job.chinese.as_deref(), Some("钠"));
        assert!(job.replace, "确认替换后 replace 要传给核心的 Watcher");
        assert_eq!(
            job.obsolete.as_deref(),
            Some(old.as_path()),
            "旧的完整路径留到新文件落稳后再删"
        );
        assert_eq!(job.file.url, "https://cdn.example/sodium.jar");

        // 没有安装目标的请求不生成作业
        let bare = crate::queue::Request::new(
            sample_mod_file("u", "a.jar", None),
            ProjectKind::Mod,
        );
        assert!(mod_download_job(&bare, 0).is_none());

        // 不替换的普通下载：replace=false、没有旧文件、无中文名时文件名原样
        let plain = crate::queue::Request::new(
            sample_mod_file("u2", "lithium.jar", None),
            ProjectKind::Mod,
        )
        .into_instance("26.3");
        let (task_file, job) = mod_download_job(&plain, 0).unwrap();
        assert_eq!(task_file.filename, "lithium.jar");
        assert_eq!(task_file.total_bytes, None);
        assert!(!job.replace);
        assert!(job.obsolete.is_none());
    }

    #[test]
    fn the_mod_download_board_runs_one_file_at_a_time_and_tracks_duplicates() {
        let job = |index: usize, url: &str| ModDownloadJob {
            index,
            file: sample_mod_file(url, &format!("m{index}.jar"), Some(10)),
            filename: format!("m{index}.jar"),
            chinese: None,
            target: "26.3".into(),
            replace: false,
            obsolete: None,
        };
        let mut board = ModDownloadBoard::default();
        assert!(!board.holds("u0"));
        board.push(job(0, "u0"));
        board.push(job(1, "u1"));
        assert!(board.holds("u0") && board.holds("u1"), "排队中的文件算在本轮里");
        assert!(!board.holds("u2"));
        // 一次只派发一份：取出的那份记为活动作业，其余仍排队
        let first = board.next_pending().expect("应取出第一份");
        assert_eq!(first.index, 0);
        assert!(board.active.is_some());
        assert!(board.holds("u0"), "正在下的那份也算在本轮里（重复点击要拦住）");
        assert_eq!(board.next_pending().map(|j| j.index), Some(1), "队列按点击顺序推进");
        assert_eq!(
            board.active.as_ref().map(|j| j.index),
            Some(1),
            "活动作业换成第二份"
        );
        assert!(board.pending.is_empty());
        assert!(board.next_pending().is_none(), "没有排队时不起新线程");
        assert_eq!(board.take_active().map(|j| j.index), Some(1));
        assert!(board.active.is_none());
        assert!(!board.holds("u0") && !board.holds("u1"), "结束后同一 url 可以重新下载");

        // 失败 / 取消后也允许重试：活动作业被取走就不在 holds 里
        board.push(job(2, "u2"));
        let _ = board.next_pending();
        assert!(board.holds("u2"));
        let _ = board.take_active();
        assert!(!board.holds("u2"));

        // clear 清掉全部状态（取消 / 完成 / 新任务顶替）
        board.generation = Some(7);
        board.cancel = Some(aicraft_core::cancel::CancelToken::new());
        board.done = 2;
        board.failed = 1;
        board.push(job(3, "u3"));
        board.clear();
        assert!(board.pending.is_empty() && board.active.is_none());
        assert!(board.generation.is_none() && board.cancel.is_none());
        assert_eq!((board.done, board.failed), (0, 0));
        assert!(!board.holds("u3"));
    }

    #[test]
    fn mod_download_finish_notices_are_neutral_on_success_and_red_only_on_failures() {
        assert_eq!(
            mod_download_notice(2, 0),
            ("模组下载完成：2 个文件".to_string(), true)
        );
        assert_eq!(
            mod_download_notice(1, 0),
            ("模组下载完成：1 个文件".to_string(), true)
        );
        assert_eq!(
            mod_download_notice(1, 1),
            ("已下载 1 个，1 个失败（详见日志）".to_string(), false)
        );
        assert_eq!(
            mod_download_notice(0, 2),
            ("2 个模组下载失败（详见日志）".to_string(), false)
        );
    }
}
