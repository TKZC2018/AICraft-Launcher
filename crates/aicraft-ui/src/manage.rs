//! 单个版本的「管理」页：加载器、模组、资源包、光影包、存档。
//!
//! 它不是主界面的一页，而是一层盖住整个窗口（含左侧主导航）的独立视图 ——
//! 进来之后视线只在这一份实例上，左上角点「返回」才回到版本列表。
//!
//! 为什么要有这一页：一个版本装好之后，用户真正要反复动的是它自己的那些
//! 东西（加模组、换资源包、备份存档、换加载器版本）。这些都散在磁盘上，
//! 让玩家自己去 `versions/<版本>/` 里翻，等于什么都没做。

use std::path::{Path, PathBuf};

use aicraft_core::instance::{self, Item};
use aicraft_core::loader::{LoaderKind, LoaderVersion};
use aicraft_core::modupdate::Check;
use aicraft_core::packexport::ExportFormat;
use aicraft_core::upgrade::{CopyGroup, CopyItem};

use crate::theme;

/// 管理页左栏的宽度（含左右内边距）。
///
/// 比主界面的导航栏（`crate::NAV_WIDTH` = 146）宽 32：这一栏要放版本号、
/// 带计数的分区名，还有「浏览更多」。两处宽度不同，所以进来时要用
/// [`theme::NavTween`] 从主界面的宽度过渡过来，不能瞬间跳；栏里的文字
/// 也在同一条时间轴上淡入，不会一帧就整块换掉。
const NAV_WIDTH: f32 = 178.0;

/// 管理页左栏进来时的起点形态：和主界面导航一样宽（146）、文字完全透明。
const NAV_ENTER_FROM: theme::NavShape = theme::NavShape::new(crate::NAV_WIDTH, 0.0);

/// 管理页左栏站定后的形态：本页自己的宽度（178）、文字完全可见。
const NAV_SETTLED: theme::NavShape = theme::NavShape::new(NAV_WIDTH, 1.0);

/// 「自动选择」到底会选中哪一个 Java。
///
/// 启动时是 `java::pick_java_choice` 按「版本清单声明的 Java 主版本」挑的，
/// 而那个主版本常常只写在继承链的父版本那一层（Fabric / Forge 的实例 json
/// 只写差异）。所以这里读完整条链再合并，跟启动那边走同一套判断——
/// 界面上写的是结论，不是「大概会是 Java 21 吧」。
///
/// 它只出现在这一页：自动会挑谁取决于**这一份版本**的清单，全局设置页
/// 没有「当前这一份」，写在那儿只会让人以为全局有个固定答案。
pub struct AutoJava {
    /// 下拉框里「自动选择」后面接的那半句，比如「自动选择 · Java 21」。
    pub text: String,
}

/// 算出「自动选择」的结果。见 [`AutoJava`]。
fn auto_java(
    game_dir: &Path,
    instance: &str,
    runtimes: Option<&[aicraft_core::java::JavaRuntime]>,
) -> AutoJava {
    let plain = || AutoJava {
        text: "自动选择".to_string(),
    };

    if instance.is_empty() {
        return plain();
    }
    // 清单读不出来（父版本没装之类）就不猜了：那种情况启动本来会先报另一个错。
    let Ok(chain) = aicraft_core::version::load_chain_from_dir(game_dir, instance) else {
        return plain();
    };
    let Ok(resolved) = aicraft_core::resolve::resolve(&chain) else {
        return plain();
    };
    // 启动那边也缺省 17（`do_launch` 里的 `unwrap_or(17)`），这里跟着来，
    // 免得同一份版本在两处写着不同的「要求」。
    let needed = resolved.java_version.major_version.unwrap_or(17);

    let Some(list) = runtimes else {
        return plain();
    };

    match aicraft_core::java::pick_java_choice(list, needed) {
        // 精确命中也好、拿更高版本顶替也好，界面上都只回答一件事：
        // 实际会启动哪一个 Java。玩家不需要在这里读一份兼容性说明。
        Some((rt, _)) => AutoJava {
            text: format!("自动选择 · Java {}", rt.major_version),
        },
        // 一个能用的都没有时没有「实际用哪个」可说，只能报缺几。
        None => AutoJava {
            text: format!("自动选择 · 缺 Java {}", needed),
        },
    }
}

/// 左侧二级导航的几个分区。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Loader,
    /// 这一份实例自己的游戏设置（Java / 内存 / JVM 参数）。
    Game,
    Mods,
    ResourcePacks,
    /// 光影包：`shaderpacks/` 里那些 zip（或解压开的文件夹）。
    ///
    /// 判据跟「备份」不是一个：这里看的是**目录在不在**，不是里面有没有东西。
    /// 原版游戏不建这个目录，装了 Iris / Oculus 之后才会被建出来 ——
    /// 连目录都没有，说明玩家压根没碰过光影，这一栏就不该出现。
    ShaderPacks,
    Saves,
    /// 世界备份：versions/<实例>/backups/ 里那些 zip。
    ///
    /// 它不在游戏目录里，而在实例自己的目录下；没有备份的时候整个分区都不出现。
    Backups,
}

impl Section {
    pub const ALL: [Section; 7] = [
        Section::Loader,
        Section::Game,
        Section::Mods,
        Section::ResourcePacks,
        Section::ShaderPacks,
        Section::Saves,
        Section::Backups,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Section::Loader => "概览",
            Section::Game => "游戏设置",
            Section::Mods => "模组",
            Section::ResourcePacks => "资源包",
            Section::ShaderPacks => "光影包",
            Section::Saves => "存档",
            Section::Backups => "备份",
        }
    }

    /// 这一栏是不是「一堆文件」。
    ///
    /// 只有文件栏才谈得上「共 N 个」「打开文件夹」「刷新」；加载器和游戏
    /// 设置没有这回事，导航后面也不该跟一个 0。
    pub fn has_files(self) -> bool {
        matches!(
            self,
            Section::Mods
                | Section::ResourcePacks
                | Section::ShaderPacks
                | Section::Saves
                | Section::Backups
        )
    }
}

/// 这一页要交给主界面的动作。
pub enum Action {
    /// 退出管理页，回到版本列表。
    Close,
    /// 重新扫一遍磁盘。
    Reload,
    /// 用资源管理器打开某个目录。
    OpenFolder(PathBuf),
    /// 删掉一个条目（路径已由本页的确认框点头过）。
    Delete(PathBuf),
    /// 展开某个加载器，去要它的可用版本列表。
    LoadLoaderVersions(LoaderKind),
    /// 把指定加载器装进这个实例（或者把已装的换成这个版本）。
    SwitchLoader { kind: LoaderKind, version: String },
    /// 把清单压平成自包含的一份（HMCL 那种写法，不再依赖父版本）。
    Flatten,
    /// 把这一份实例的资源挨个对一遍清单，缺什么列出来。
    VerifyResources,
    /// 删掉打开着的这一份实例（还要主界面再确认一次）。
    DeleteInstance,
    /// 挨个问 Modrinth：这些模组里哪些有新版本。
    CheckUpdates,
    /// 更新其中某一个（按盘上那个 jar 定位）。
    UpdateMod(PathBuf),
    /// 启用 / 停用一个模组（按盘上那个 jar 定位）。
    ToggleMod { path: PathBuf, enabled: bool },
    /// 把勾中的这几个更新一遍（「全部更新」那张表点头之后）。
    UpdatePicked(Vec<PathBuf>),
    /// 把这一份实例的游戏设置写回它自己的目录。
    ///
    /// 整份一起传：设置页里几个字段互相牵制（自动/手动、勾选框与下面的值），
    /// 分开传反而要给每个字段编一套动作。
    SaveGameConfig(Box<aicraft_core::instancecfg::InstanceConfig>),
    /// 把这一份实例换到另一个原版底座上（加载器种类不变）。
    ChangeGameVersion(String),
    /// 给升级对话框要一份「这一版下的加载器版本」清单。
    LoadUpgradeLoaderVersions {
        kind: LoaderKind,
        game_version: String,
    },
    /// 版本升级：复制成一份挂在更高版本上的新实例。
    Upgrade(Box<UpgradeAsk>),
    /// 用系统浏览器打开一个地址（模组信息气泡里那几条链接）。
    OpenUrl(String),
    /// 把这一份实例打成一个能分享的整合包。
    ExportPack {
        format: ExportFormat,
        name: String,
        version: String,
        /// 玩家勾中的顶层条目（`mods`、`config`、`saves` …）。
        include: Vec<String>,
    },
    /// 去资源下载页给这一份实例找模组：装到哪儿、游戏版本、加载器都按它设好。
    DownloadMods {
        /// 装进哪个实例（版本目录名）。
        instance: String,
        /// 这一份实例挂在哪个原版上。
        game_version: String,
        /// 它用的加载器；纯原版没有。
        loader: Option<LoaderKind>,
    },
}

impl Action {
    /// 给操作日志用的一句话。
    pub fn describe(&self) -> String {
        match self {
            Action::Close => "管理页：返回上一页".to_string(),
            Action::Reload => "管理页：重新扫描".to_string(),
            Action::OpenFolder(path) => format!("管理页：打开文件夹 {}", path.display()),
            Action::Delete(path) => format!("管理页：删除 {}", path.display()),
            Action::LoadLoaderVersions(kind) => {
                format!("管理页：查看 {} 可用版本", kind.label())
            }
            Action::SwitchLoader { kind, version } => {
                format!("管理页：把加载器换成 {} {}", kind.label(), version)
            }
            Action::ChangeGameVersion(version) => {
                format!("管理页：把游戏版本换成 {}", version)
            }
            Action::LoadUpgradeLoaderVersions { kind, game_version } => {
                format!("管理页：查 {} 在 {} 下的版本", kind.label(), game_version)
            }
            Action::Upgrade(ask) => format!(
                "管理页：将 {} 升级至 {}（迁移 {} 项）",
                ask.instance,
                ask.to_game_version,
                ask.picks.len()
            ),
            Action::Flatten => "管理页：压平清单".to_string(),
            Action::VerifyResources => "管理页：校验资源".to_string(),
            Action::DeleteInstance => "管理页：删除这一份实例（等确认）".to_string(),
            Action::CheckUpdates => "管理页：检查模组更新".to_string(),
            Action::UpdateMod(path) => format!("管理页：更新 {}", path.display()),
            Action::ToggleMod { path, enabled } => format!(
                "管理页：{} {}",
                if *enabled { "启用" } else { "停用" },
                path.display()
            ),
            Action::UpdatePicked(paths) => format!("管理页：更新 {} 个模组", paths.len()),
            Action::OpenUrl(url) => format!("管理页：打开 {}", url),
            Action::ExportPack {
                format,
                name,
                version,
                include,
            } => format!(
                "管理页：导出 {}（{} {}，带上 {}）",
                format.label(),
                name,
                version,
                include.join("、")
            ),
            Action::DownloadMods { instance, .. } => {
                format!("管理页：去给 {} 下载模组", instance)
            }
            Action::SaveGameConfig(config) => {
                if config.follow_global {
                    "管理页：游戏设置改为沿用全局".to_string()
                } else {
                    format!(
                        "管理页：游戏设置改为单独一套（内存 {} MiB，窗口 {}，Java {}，JVM 调优{}）",
                        config.memory_mb(),
                        crate::window_choice::text(
                            config.window_mode,
                            config.window_width,
                            config.window_height,
                        ),
                        match &config.java_path {
                            Some(path) => path.display().to_string(),
                            None => "自动".to_string(),
                        },
                        if config.tune_jvm { "开启" } else { "关闭" },
                    )
                }
            }
        }
    }
}

/// 「校验资源」全部完整时，页头右侧弹出的那一条短暂提示。
///
/// 只记起点时刻；淡入、停留、淡出由 [`verify_toast_frame`] 按已经过去
/// 多少秒算。重复触发时整块换新，旧计时自然作废。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VerifyToast {
    /// 起点（egui 秒）。触发时先留空，第一次画的那一帧才用当时的时间钉住 ——
    /// 后台回报发生在 `poll()` 里，那会儿手里没有时钟，也不该用墙钟去猜。
    started: Option<f64>,
}

impl VerifyToast {
    fn new() -> Self {
        Self { started: None }
    }

    /// 已经过去多少秒：第一次问时把起点钉在 `now`，之后不再重设。
    fn elapsed(&mut self, now: f64) -> f32 {
        let start = *self.started.get_or_insert(now);
        (now - start).max(0.0) as f32
    }
}

/// 提示淡入时长（秒）。
const VERIFY_TOAST_IN_SECS: f32 = 0.15;
/// 提示完全可见的停留时长（秒）。
const VERIFY_TOAST_HOLD_SECS: f32 = 2.50;
/// 提示淡出时长（秒）。
const VERIFY_TOAST_OUT_SECS: f32 = 0.35;
/// 提示总寿命（秒）：淡入 + 停留 + 淡出 = 3.00 秒。
const VERIFY_TOAST_SECS: f32 = VERIFY_TOAST_IN_SECS + VERIFY_TOAST_HOLD_SECS + VERIFY_TOAST_OUT_SECS;
/// 入场时从下方浮上来多少（逻辑像素）。
const VERIFY_TOAST_RISE_PX: f32 = 6.0;
/// 提示文字。书面语、简洁明确；失败时走原来的 `verify_prompt` 弹窗，文案不动。
const VERIFY_TOAST_TEXT: &str = "校验完成，资源完整";
/// 提示中心相对右侧内容区水平中线向左让多少（逻辑像素）。
///
/// 默认 900×620 逻辑像素的窗口（125% 缩放即 1125×775 的截屏）下，右侧内容区
/// 中线在 x≈539，让 50 后到 x≈489（截屏 ≈611），正落在用户标出的那块空白中间。
const VERIFY_TOAST_SHIFT_LEFT: f32 = 50.0;
/// 提示框顶沿相对右侧内容区顶沿往下多少（逻辑像素）。
///
/// 提示框高 38（上下内边距 8 + 一行内容 22；含描边，由渲染测试钉住
/// `[517,53]-[686,91]`）。几何中心因此落在内容区顶沿 + 15 + 19 = +34，
/// 即 38 + 34 = 72：和「概览」标题中线（67）同一水平行、略低 5px，底沿 91
/// 正好落到第一张卡片顶沿，不压卡片。
///
/// 用 `pivot(CENTER_TOP)` 钉住顶沿，而不按中心对齐：`Area` 的 sizing pass
/// 量到的尺寸比实际矮 4px，按 CENTER_CENTER 摆会让第一帧下移 2px、下一帧再跳回去；
/// 钉住上沿后第一帧起位置就是最终位置（横向的宽度在 sizing pass 已量准）。
/// 真实 900×620 逻辑窗口（125% 缩放即 1125×775 截屏）下中心在逻辑 (489,72)，
/// 即物理约 (611,90) —— 在玩家红框中心 (601,93.5) 附近；框纵跨物理约 66..114。
const VERIFY_TOAST_TOP: f32 = 15.0;

/// 提示这一帧的样子：整条的不透明度、相对最终位置还往下偏多少像素、是否可见。
#[derive(Clone, Copy, Debug, PartialEq)]
struct VerifyToastFrame {
    alpha: f32,
    rise: f32,
    visible: bool,
}

/// 校验完成提示在「已经过去 `elapsed` 秒」这一刻的样子。
///
/// - 动画开着：`0..0.15` 三次缓出淡入并从下方 6px 浮到位；`0.15..2.65` 完全可见；
///   `2.65..3.00` 线性淡出；`>= 3.00`（或负数）不可见。
/// - 动画关着：显示期间始终 `alpha = 1`、`rise = 0`，不播淡入淡出与位移；
///   到 3.00 秒同样到期消失。
fn verify_toast_frame(elapsed: f32, animate: bool) -> VerifyToastFrame {
    let hidden = VerifyToastFrame {
        alpha: 0.0,
        rise: 0.0,
        visible: false,
    };
    if !(0.0..VERIFY_TOAST_SECS).contains(&elapsed) {
        return hidden;
    }
    if !animate {
        return VerifyToastFrame {
            alpha: 1.0,
            rise: 0.0,
            visible: true,
        };
    }
    if elapsed < VERIFY_TOAST_IN_SECS {
        let t = elapsed / VERIFY_TOAST_IN_SECS;
        let rest = 1.0 - t.clamp(0.0, 1.0);
        let eased = 1.0 - rest * rest * rest;
        return VerifyToastFrame {
            alpha: eased,
            rise: VERIFY_TOAST_RISE_PX * (1.0 - eased),
            visible: true,
        };
    }
    if elapsed < VERIFY_TOAST_IN_SECS + VERIFY_TOAST_HOLD_SECS {
        return VerifyToastFrame {
            alpha: 1.0,
            rise: 0.0,
            visible: true,
        };
    }
    let t = ((elapsed - VERIFY_TOAST_IN_SECS - VERIFY_TOAST_HOLD_SECS) / VERIFY_TOAST_OUT_SECS)
        .clamp(0.0, 1.0);
    let alpha = 1.0 - t;
    VerifyToastFrame {
        alpha,
        rise: 0.0,
        visible: alpha > 0.0,
    }
}

pub struct State {
    /// 实例名（也就是 `versions/<名字>/`）。
    pub version: String,
    /// 它挂在哪个原版版本上。
    pub mc_version: String,
    /// 上游 id（`_aicraftOfficialId`），用来认出加载器。
    pub official_id: String,
    pub section: Section,
    /// 这一份实例自己的目录（`versions/<实例名>`），跟共享/隔离无关。
    pub version_path: PathBuf,
    /// 游戏实际使用的目录：隔离实例是版本目录，共享模式是 `.minecraft` 根。
    pub root: PathBuf,
    pub shared: bool,
    pub mods: Vec<Item>,
    /// 每个模组在列表第一行该写什么名字（`钠（Sodium）`，没译名就只是英文名）。
    ///
    /// 名字得读 jar 才知道，而列表每帧都画：所以在 `reload` 里一次算完，
    /// 画的时候只查这张表。键是**整个路径** —— 不同实例里同名的两个 jar
    /// 是两件东西。
    pub mod_titles: std::collections::HashMap<PathBuf, String>,
    /// 还等着后台按指纹认的模组：路径 → (大小, 修改时间)。
    ///
    /// `reload` 只把还没认出来的排进来，`main` 每帧捞一趟送去后台 ——
    /// 算指纹要读完整个 jar，几百个模组加起来是好几秒，不能在画界面的线程上做。
    /// 认出来之后，气泡里的 Modrinth 链接才指向真页面（见 [`resolved_project`]）。
    pub slug_asks: std::collections::HashMap<PathBuf, aicraft_core::modslug::Ask>,
    pub packs: Vec<Item>,
    /// `shaderpacks/` 里的光影包。
    pub shaderpacks: Vec<Item>,
    /// 盘上有没有 `shaderpacks/` 这个目录。
    ///
    /// 单独记一个布尔值而不是每帧去问磁盘：这一栏出不出现就靠它，
    /// 而「有没有东西」不是判据 —— 空目录照样该让人点进去放东西。
    pub has_shaderpacks: bool,

    pub saves: Vec<Item>,
    /// 实例自己目录下 backups/ 里的世界备份（zip）。
    pub backups: Vec<Item>,
    pub error: Option<String>,
    pub loader: Option<(LoaderKind, String)>,
    /// 当前展开着哪个加载器（同一时刻只展开一个）。
    pub loader_open: Option<LoaderKind>,
    pub loader_versions: Vec<LoaderVersion>,
    pub loader_loading: bool,
    pub loader_error: Option<String>,
    /// 已经拿过「哪个加载器 + 哪个原版」的列表，避免每帧重发请求。
    pub loader_for: Option<(LoaderKind, String)>,
    /// 等用户确认删除的条目。
    pub pending_delete: Option<PathBuf>,
    /// 清单声明了父版本、而那个父版本**不在盘上**时，记下它的名字。
    ///
    /// 只有这种情况才真的启动不了，也才需要指引玩家去压平；
    /// 父版本好好装着的实例一切正常，界面上不该为它多占一行。
    pub missing_parent: Option<String>,
    /// 上次「检查更新」的结果，与 `mods` 一一对应（按路径认）。
    pub updates: Vec<Check>,
    /// 检查 / 更新正在跑时的一句话，界面据此禁用按钮。
    pub update_busy: Option<String>,
    /// 更新完留一句结果在标题旁边，不用去翻日志。
    pub update_notice: Option<(String, bool)>,
    /// 「校验资源」全部完整后的短暂提示；None = 没在显示（或刚过期被清掉）。
    ///
    /// 挂在 `State` 上而不是 App 上：它随这份实例的管理页生灭，退出管理页
    /// 或换到另一份实例时自然不再画；换分栏不会重建 `State`，计时不重置。
    pub verify_toast: Option<VerifyToast>,
    /// 「全部更新」那张勾选表的草稿；None 表示没开着。
    ///
    /// 里面存的是**勾中的那些 jar 的路径**，不是下标：对话框开着的时候
    /// 后台可能刚重扫完一遍磁盘，下标会指到别的行上去，路径不会。
    pub update_pick: Option<Vec<PathBuf>>,
    /// 这一份实例自己的游戏设置（Java / 内存 / JVM 参数）。
    ///
    /// 存在 `versions/<实例>/aicraft-instance.json`，跟实例目录待在一起；
    /// 默认是「沿用全局」，玩家取消勾选才开始有自己的一套。
    pub game: aicraft_core::instancecfg::InstanceConfig,
    /// 导出整合包那张对话框的草稿；None 表示没开着。
    pub export: Option<ExportDraft>,
    /// 导出正在跑时的一句话（按钮据此变灰）。
    pub exporting: Option<String>,
    /// 上一次导出的结果，留在页面上让人看得见。
    pub export_notice: Option<(String, bool)>,
    /// 「更改游戏版本」那张对话框的草稿；None 表示没开着。
    pub change_game: Option<ChangeGameDraft>,
    /// 「版本升级」那张对话框的草稿；None 表示没开着。
    pub upgrade: Option<UpgradeDraft>,
    /// 模组信息气泡；开着的时候是 `Some`，记着那一行和三条链接。
    pub mod_info: Option<ModInfo>,
    /// 调试用：`AICRAFT_MOD_INFO=<片段>` 时，画到那一行就把气泡摊开。
    ///
    /// 模拟点击在 egui 上不可靠（要抢前台、还要绕过输入法），验气泡只能靠
    /// 这个口子 —— 真点一次留给人自己做。
    pub info_ask: Option<String>,
    /// 点了感叹号、但那张卡还没整张露在视野里时，先记在这儿。
    ///
    /// 列表滚到一半就点开的话，卡片下半截还压在滚动区的边上，糊底把这一块
    /// 露出来就成了一条被切掉的卡。所以先滚到中间、等它整张可见了再开气泡。
    pub info_pending: Option<PathBuf>,
    /// 排队期间上一次看到的卡片矩形。
    ///
    /// 自动滚动是带缓动的，位置还在动的时候开气泡，糊底那张定格就会停在
    /// 中途的某一帧 —— 卡片看着就和列表对不上了。连着两帧位置一样了才算
    /// 落定，那时才开。
    pub info_rect: Option<egui::Rect>,
    /// 排队期间有没有请求过滚动。请求过就必须等落定；本来就整张可见的
    /// 那一种当场开，不用白等一帧。
    pub info_scrolled: bool,
    /// 页头开始从上往下落的时刻；None = 早就落位了。
    ///
    /// 进这一页、或者在左栏换了分区，都该重新播一次 —— 换了一栏等于换了
    /// 一页内容，标题和列表一起重来才读得出「这是一份新的东西」。
    pub head_at: Option<theme::Clock>,
    /// 列表逐行进场的起点；None = 这一批早就进场完了。
    pub reveal_at: Option<theme::Clock>,
    /// 左栏从主界面导航的形态（146、文字透明）过渡到本页形态（178、文字完全可见）。
    ///
    /// 每次新进管理页都从主界面的 146 起跑（`State::new`），宽出来那 32
    /// 像素是慢慢长出来的，不是一下子蹦出来的；文字走同一条时钟淡入。
    /// 换分区、刷新都不重来。
    pub nav_enter: theme::NavTween,
    /// 是不是从首页那颗齿轮进来的。
    ///
    /// 只影响一件事：左上角「返回」该回到主页还是版本列表。管理页盖住
    /// 整个窗口时侧栏是藏着的，看不出页号，来路得自己记着。
    pub from_home: bool,
    /// 左栏最底下那组「浏览更多」展开了没有。
    ///
    /// 它不是一个分区，是一组「打开磁盘上某处」的快捷方式：点它不会换页，
    /// 只会弹出资源管理器。所以状态跟 `section` 分开记。
    pub more_open: bool,
}

/// 「更改游戏版本」对话框里选的东西。
///
/// 候选是**官方清单里的 Minecraft 版本**（跟「下载版本」页同一份数据），
/// 不是盘上的实例：这里要换的是这一份实例踩着的那个原版底座，跟
/// 「装过哪些实例」没有关系。没装过的版本也能选——点下去会先把它装上。
pub struct ChangeGameDraft {
    /// 搜索框里的字，用来筛版本号。
    pub query: String,
    /// 想换到的那个游戏版本。
    pub target: String,
}

/// 模组信息气泡里那三条跳转地址。
///
/// 三条都从 jar 自己身上问出来：slug 是加载器那边的 id，百科是表里查的，
/// GitHub 是作者写在清单里的。哪条没问到就留 `None` —— 界面上那颗键锁着，
/// 而不是把玩家送去一个 404。
#[derive(Default)]
pub struct Links {
    pub modrinth: Option<String>,
    pub mcmod: Option<String>,
    pub github: Option<String>,
}

/// 开着的那颗模组信息气泡。
///
/// 记着那一行的矩形：整屏糊掉之后，要把这一块从糊底上原样露出来，
/// 好让人看清「说的是这一个」。
pub struct ModInfo {
    pub path: PathBuf,
    /// 第一行那个名字（`钠（Sodium）`）。
    pub title: String,
    /// 盘上那个文件名，连后缀。
    pub file: String,
    /// 那一张卡片在屏幕上的位置（含内边距与圆角，不只是里面那行字）。
    /// 糊底要把这一整块原样露出来，形状得跟卡片一模一样。
    pub card: egui::Rect,
    /// 感叹号键的中心：气泡横向对齐它，纵向则让开整张卡片。
    pub at: egui::Pos2,
    /// 上一帧量到的气泡高度。判断「上面放不放得下」要用，第一帧还没有。
    pub height: Option<f32>,
    pub links: Links,
    pub veil: crate::launchview::Veil,
    pub pop_at: Option<Option<theme::Clock>>,
}

impl ModInfo {
    /// 新开一个：把这一份模组的来路问一遍（只开这一个 jar，点一次算一次）。
    fn about(item: &Item, title: String, card: egui::Rect, at: egui::Pos2) -> ModInfo {
        ModInfo {
            path: item.path.clone(),
            title,
            file: item.name.clone(),
            card,
            at,
            links: mod_links(item),
            height: None,
            veil: {
                let mut veil = crate::launchview::Veil::new();
                // 糊底要留一份没磨过的原图：被点中的那一行待会儿得从糊底上
                // 原样露出来。这事儿要在 `request` 之前说，截图只抓一次。
                veil.want_sharp = true;
                veil
            },
            pop_at: None,
        }
    }
}

/// 这个模组在三个站上各自的地址（问不到的留空）。
fn mod_links(item: &Item) -> Links {
    let identity = cached_identity(item);
    // 一次读回来连链接一起拿：Modrinth 那边只有 `id`，百科那边要英文名。
    let github = aicraft_core::modmeta::read_meta(&item.path)
        .ok()
        .flatten()
        .and_then(|meta| meta.github);
    // Modrinth 的项目地址用的是**短名**，而 jar 里的 id 常常不是它
    // （`antideath-survival-assistant` 那份 jar 里写的是 `asa`，拼出来是个
    // 软 404：HTTP 200、页面标题却是「Project not found」）。
    // 所以先问后台按文件指纹认出来的结果。
    let modrinth = match resolved_project(item) {
        // 认出来了：就是这一份项目的页面
        Some(project) => Some(project.page()),
        // 问过了，Modrinth 上没有这一份（自己编译的、改过的、别处下的）。
        // 这时按 id 硬拼出来的页面也不存在，锁着比送人去一页「找不到」好。
        None if asked_before(&ask_of(item)) => None,
        // 后台还没算完指纹：先按 id 猜一步。`sodium`、`fabric-api` 这类 id
        // 正是短名，猜中的概率很高；猜错的等识别跑完，下次开气泡就是对的。
        //
        // id 来自本地 jar，作者想写什么都行；地址最后要交给 `explorer.exe`，
        // 所以先确认它「像个 slug」，不像就宁可锁着 —— 反正那颗键本来就只是帮忙。
        None => {
            if aicraft_core::modmeta::looks_like_slug(&identity.id) {
                Some(format!("https://modrinth.com/mod/{}", identity.id))
            } else {
                None
            }
        }
    };
    Links {
        modrinth,
        mcmod: aicraft_core::modzh::page_of(&identity),
        github,
    }
}

/// 后台按文件指纹认出来的 Modrinth 项目：jar 的路径 → 项目。
///
/// 算指纹要读完整个 jar（几百 MB 的整合包模组就是几秒），所以它只发生在
/// 后台线程里，这边只查表。为什么是这个函数级的东西而不是 `State` 的字段：
/// 同一份 jar 在这一份实例里认出来之后，换一份实例、或者关掉管理页再进来，
/// 那个答案都不会变 —— 挂在这一层就不必每开一次页面重新灌一遍。
type ProjectMap = std::collections::HashMap<PathBuf, aicraft_core::modslug::Project>;
static RESOLVED: std::sync::OnceLock<std::sync::Mutex<ProjectMap>> = std::sync::OnceLock::new();

/// 把后台认出来的结果并进来。
///
/// 由 `main` 在识别线程交回结果时调用。重复并同一条没关系：后到的覆盖先到的，
/// 而同一个文件指纹对应的是同一个项目。
pub fn remember_projects(found: Vec<(PathBuf, aicraft_core::modslug::Project)>) {
    if found.is_empty() {
        return;
    }
    let map = RESOLVED.get_or_init(Default::default);
    if let Ok(mut map) = map.lock() {
        for (path, project) in found {
            map.insert(path, project);
        }
    }
}

/// 这一份 jar 认得出来是哪个 Modrinth 项目吗。
fn resolved_project(item: &Item) -> Option<aicraft_core::modslug::Project> {
    let map = RESOLVED.get()?;
    let map = map.lock().ok()?;
    map.get(&item.path).cloned()
}

/// 已经问过、Modrinth 上确实没有的那些：（路径, 大小, 修改时间）。
///
/// 没有这一份，认不出来的 jar 会在每次 `reload` 之后重新排队 —— 玩家每进一次
/// 管理页就要为它们重算一遍指纹，而答案永远是「没有」。
type Asked = std::collections::HashSet<(PathBuf, u64, Option<u64>)>;
static ASKED: std::sync::OnceLock<std::sync::Mutex<Asked>> = std::sync::OnceLock::new();

/// 记下这一批「问过了，没有」。
pub fn remember_asked(asks: &[aicraft_core::modslug::Ask]) {
    if asks.is_empty() {
        return;
    }
    let set = ASKED.get_or_init(Default::default);
    if let Ok(mut set) = set.lock() {
        for ask in asks {
            set.insert((ask.path.clone(), ask.bytes, ask.modified));
        }
    }
}

/// 一个条目对应的那一问（大小和修改时间就够判断「还是不是同一份东西」）。
fn ask_of(item: &Item) -> aicraft_core::modslug::Ask {
    aicraft_core::modslug::Ask {
        path: item.path.clone(),
        bytes: item.bytes,
        modified: item.modified,
    }
}

/// 这一份是不是已经问过、Modrinth 上没有。
fn asked_before(ask: &aicraft_core::modslug::Ask) -> bool {
    ASKED
        .get()
        .and_then(|set| set.lock().ok())
        .is_some_and(|set| set.contains(&(ask.path.clone(), ask.bytes, ask.modified)))
}

/// 气泡里的一行跳转键。返回 true 表示这一次点了它。
///
/// 没有地址的那几行照样画出来，只是灰着、右边挂一把小锁：玩家要能看出
/// 「这里本该有个链接，只是作者没填」，而不是以为少了什么。
fn link_row(ui: &mut egui::Ui, label: &str, url: Option<&str>) -> bool {
    let enabled = url.is_some();
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), 26.0),
        if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    let hot = theme::hover_t(
        ui.ctx(),
        response.id.with("hover"),
        enabled && (response.hovered() || response.is_pointer_button_down_on()),
    );
    let painter = ui.painter();
    if hot > 0.0 {
        painter.rect_filled(
            rect,
            egui::CornerRadius::same(theme::RADIUS_CONTROL),
            theme::hover_fill(egui::Color32::TRANSPARENT, theme::accent_soft(), hot),
        );
    }
    painter.text(
        rect.left_center() + egui::vec2(8.0, 0.0),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(12.5),
        if enabled { theme::TEXT } else { theme::TEXT_FAINT },
    );
    if !enabled {
        draw_lock(painter, rect.right_center() - egui::vec2(12.0, 0.0), theme::TEXT_FAINT);
    }
    if enabled {
        theme::hand(response).clicked()
    } else {
        response.on_hover_text("作者未提供此地址");
        false
    }
}

/// 一把小锁：半圆提手 + 方身子。
fn draw_lock(painter: &egui::Painter, center: egui::Pos2, ink: egui::Color32) {
    // 提手画成一段弧而不是整圆：整圆的下半截会从身子里穿出来，
    // 12 像素见方的东西上那两道线看着就像个错字。
    let arc: Vec<egui::Pos2> = (0..=8)
        .map(|i| {
            let a = std::f32::consts::PI * (1.0 - i as f32 / 8.0);
            center + egui::vec2(3.0 * a.cos(), -1.2 - 3.0 * a.sin())
        })
        .collect();
    painter.add(egui::Shape::line(arc, egui::Stroke::new(1.2, ink)));
    painter.rect_stroke(
        egui::Rect::from_center_size(center + egui::vec2(0.0, 1.8), egui::vec2(8.4, 6.4)),
        egui::CornerRadius::same(2),
        egui::Stroke::new(1.2, ink),
        egui::StrokeKind::Inside,
    );
}

/// 气泡的宽度。
const BUBBLE_W: f32 = 246.0;
/// 还不知道真实高度时按这个估：量过截图，三条跳转键的气泡是 178 逻辑像素
/// （222 物理像素 / 1.25 缩放）。
///
/// 估偏了也只影响**第一帧**挑「上还是下」——`pop_in` 从零开始放大，那一帧
/// 气泡还只是个小点，翻面看不出来；第二帧起就用真实高度了。
const BUBBLE_TALL: f32 = 178.0;
/// 气泡与卡片之间留的空。
const BUBBLE_GAP: f32 = 8.0;

/// 气泡该摆在哪儿：横向对齐感叹号键，纵向挂在**整张卡片**的外面。
///
/// 不挂在键下面是有原因的 —— 键本身就在卡片里，从键往下十几像素的话，
/// 气泡的脑袋仍压在卡片边上、紧贴着那几颗按钮，看着像被按钮顶住了；
/// 而玩家点感叹号正是为了看气泡，挡住的偏偏是同一行的文件夹和垃圾桶。
/// 让开一整张卡，按钮就再也不会被挡。
///
/// 下面放得下就往下；放不下才翻到上面；两头都放不下（窗口拖得很矮）就
/// 还是往下，交给 `Area::constrain` 兜着 —— 宁可压住一点，也别飘出屏幕。
fn bubble_pos(card: egui::Rect, at: egui::Pos2, height: f32, screen: egui::Rect) -> egui::Pos2 {
    let below_y = card.bottom() + BUBBLE_GAP;
    let above_y = card.top() - BUBBLE_GAP - height;
    let below = below_y + height < screen.bottom() || above_y < screen.top();
    egui::pos2(at.x - BUBBLE_W + 13.0, if below { below_y } else { above_y })
}

/// 在 `area` 上铺一层看不见的拦截层，把这一片的点击全按在自己身上。
///
/// 糊底只是一张画上去的图，它的 Area 是 `interactable(false)`，压根不参与命中
/// 判定 —— 底下的按钮照样收得到点击：一下同时触发「点外面收起」和那颗按钮自己，
/// 点的是开关就顺手把模组关了，点的是分栏就换了页，看着像手滑。
///
/// 所以得另铺一层真的能吃点击的空 Area。**要建在气泡之后**：egui 判断「这一点
/// 最上面是谁」看的是当前帧已经登记过的层，先建拦截层的话它会把气泡里的链接
/// 也一起吃掉。
fn block_clicks(ctx: &egui::Context, area: egui::Rect) -> egui::Response {
    let id = egui::Id::unique("aicraft-block-clicks");
    egui::Area::new(id)
        .order(egui::Order::Middle)
        .fixed_pos(area.min)
        .show(ctx, |ui| {
            // 两件事都得做：`set_min_size` 把这一层撑到整块区域，`layer_id_at`
            // 才会在这一片认出它；`interact` 显式登记一个盖满区域的控件，
            // 点击才真的落在它身上 —— 只 `allocate_response` 的话层是登记了，
            // 反应却是空的，底下的按钮照样收得到。
            ui.set_min_size(area.size());
            ui.interact(area, id.with("shield"), egui::Sense::click_and_drag())
        })
        .inner
}

/// 模组信息气泡。
///
/// 除了被点中的那一行和这张气泡，别处都糊掉 —— 整个界面在说
/// 「现在只看这一个」。糊底照对话框那样整屏盖严，只把那一行的位置从
/// 底片上原样放出来（[`crate::launchview::Veil::paint_keeping`]）：这样
/// 边界正好落在卡片自己的边上，不会在阴影里切出一道硬线。
fn mod_info_popup(ctx: &egui::Context, state: &mut State) -> Option<Action> {
    let mut info = state.mod_info.take()?;
    // 那一份模组要是被删了、或者人已经走去了别的分栏，气泡就不该还挂着。
    if state.section != Section::Mods || !state.mods.iter().any(|item| item.path == info.path) {
        return None;
    }

    let mut action = None;
    let mut close = false;

    // 糊底和对话框同一个做法：先抓一张干净界面，下一帧磨糊了铺上去。
    info.veil.request(ctx);
    if !info.veil.ready() {
        state.mod_info = Some(info);
        return None;
    }
    let animate = theme::animations_on();
    let pop = theme::pop_in(&mut info.pop_at, animate, ctx);
    let (scale, veil_alpha) = match pop {
        Some(pop) => (pop.scale, pop.veil),
        None => (1.0, 1.0),
    };
    // 露出来的范围就是卡片自己那一块，不往外扩：扩一点儿，清楚区和糊底之间
    // 就多出一圈「既不是卡片也不是背景」的东西，看着像糊漏了。
    info.veil
        .paint_keeping(ctx, info.card, theme::CARD_RADIUS, veil_alpha);

    // 高度要画一帧才量得出来，第一帧先按内容估一个，之后用真实值 ——
    // 否则位置会在第一帧跳到第二帧，看着像气泡自己弹了一下。
    let screen = ctx.content_rect();
    let height = info.height.unwrap_or(BUBBLE_TALL);
    let pos = bubble_pos(info.card, info.at, height, screen);
    let response = egui::Area::new(egui::Id::unique("aicraft-mod-info"))
        .order(egui::Order::Foreground)
        .fixed_pos(pos)
        .constrain(true)
        // 淡入由弹出曲线负责，不要 egui 自带的那一份。
        .fade_in(false)
        .show(ctx, |ui| {
            theme::popup_frame().show(ui, |ui| {
                ui.set_width(BUBBLE_W - 12.0);
                ui.label(
                    egui::RichText::new(&info.title)
                        .size(12.5)
                        .strong()
                        .color(theme::TEXT),
                );
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(&info.file)
                            .size(10.0)
                            .color(theme::TEXT_FAINT),
                    )
                    .truncate(),
                );
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(2.0);
                let url = info.links.modrinth.clone();
                if link_row(ui, "Modrinth", url.as_deref()) {
                    action = Some(Action::OpenUrl(url.unwrap_or_default()));
                }
                let url = info.links.mcmod.clone();
                if link_row(ui, "模组百科", url.as_deref()) {
                    action = Some(Action::OpenUrl(url.unwrap_or_default()));
                }
                let url = info.links.github.clone();
                if link_row(ui, "GitHub", url.as_deref()) {
                    action = Some(Action::OpenUrl(url.unwrap_or_default()));
                }
            });
        });
    info.height = Some(response.response.rect.height());
    theme::pop_layer(
        ctx,
        egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::unique("aicraft-mod-info"),
        ),
        response.response.rect.center(),
        scale,
    );

    // 糊底只是画上去的，底下的按钮照样点得动 —— 铺一层拦截层按住它们。
    // 建在气泡之后，气泡里的链接才不会被它吃掉。
    block_clicks(ctx, screen);

    // 点气泡外面收起来。判据看的是「点在哪」，不指望拦截层有没有抢到这一次：
    // 拦截层只负责别让底下的按钮跟着动。
    if let Some(pos) = ctx.input(|i| i.pointer.interact_pos())
        && ctx.input(|i| i.pointer.any_click())
        && !response.response.rect.contains(pos)
    {
        close = true;
    }
    if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        close = true;
    }
    // 滚一下那一行就跑掉了，洞还留在原地 —— 直接收起，别让糊底去糊错地方。
    if ctx.input(|i| i.smooth_scroll_delta.y.abs() > 0.5) {
        close = true;
    }
    // 点了链接就收：接下来该看浏览器了。
    if action.is_some() {
        close = true;
    }

    if !close {
        state.mod_info = Some(info);
    }
    action
}


impl ChangeGameDraft {
    /// 开一张新草稿：选中项先落在现在这一版上，玩家得自己挑个别的。
    pub fn new(current: &str) -> Self {
        ChangeGameDraft {
            query: String::new(),
            target: current.to_string(),
        }
    }

    /// 这个版本号要不要出现在列表里。
    pub fn matches(&self, id: &str) -> bool {
        let query = self.query.trim().to_lowercase();
        query.is_empty() || id.to_lowercase().contains(&query)
    }

    /// 有没有真的换了一个版本。
    pub fn changed(&self, current: &str) -> bool {
        !self.target.trim().is_empty() && self.target != current
    }
}

/// 导出对话框里填的东西。
pub struct ExportDraft {
    pub format: ExportFormat,
    pub name: String,
    pub version: String,
    /// 实例根目录下可以带走的东西，目录在前、文件在后。
    pub rows: Vec<aicraft_core::packexport::ExportEntry>,
    /// 勾中的那些（按名字，和 `rows` 一一对应地查）。
    ///
    /// 用名字而不是下标：重新扫一遍实例之后 `rows` 会变，下标对不上就
    /// 会静默地把勾选挪到别的目录上。
    pub ticked: Vec<String>,
}

impl ExportDraft {
    /// 开一张新草稿：名字默认跟着实例走，版本先给个 1.0.0。
    ///
    /// `rows` 是 [`aicraft_core::packexport::catalog`] 列出来的东西，勾选
    /// 先落在 `default_on` 的那几样上（模组、配置、资源包、光影包、
    /// options.txt），存档和日志留着让玩家自己决定。
    pub fn new(instance: &str, rows: Vec<aicraft_core::packexport::ExportEntry>) -> Self {
        let ticked = rows
            .iter()
            .filter(|row| row.default_on)
            .map(|row| row.name.clone())
            .collect();
        ExportDraft {
            format: ExportFormat::Modrinth,
            name: instance.to_string(),
            version: "1.0.0".to_string(),
            rows,
            ticked,
        }
    }

    /// 名字不能是空的：整合包里没名字，别人装完根本不知道这是什么。
    pub fn usable(&self) -> bool {
        !self.name.trim().is_empty()
    }

    /// 这一项勾了没有。
    pub fn is_ticked(&self, name: &str) -> bool {
        self.ticked.iter().any(|t| t == name)
    }

    /// 勾上或取消勾选。
    pub fn toggle(&mut self, name: &str) {
        match self.ticked.iter().position(|t| t == name) {
            Some(index) => {
                self.ticked.remove(index);
            }
            None => self.ticked.push(name.to_string()),
        }
    }

    /// 勾中的一共有多少个文件、多少字节。
    pub fn picked(&self) -> (usize, u64) {
        self.rows
            .iter()
            .filter(|row| self.is_ticked(&row.name))
            .fold((0usize, 0u64), |(files, bytes), row| {
                (files + row.files, bytes + row.bytes)
            })
    }

    /// 能不能点「选择位置并导出」。
    ///
    /// 除了名字，还要求至少勾了一样：一个空包别人装上去什么都没有，
    /// 与其让他等半天再看到一句报错，不如按钮现在就灰着。
    pub fn can_export(&self) -> bool {
        self.usable() && !self.ticked.is_empty()
    }
}

/// 版本升级要交给主界面的东西。
///
/// 只带「玩家选了什么」，不带 upgrade 那边算出来的计划：模组要问 Modrinth，
/// 那是网络活，得在主线程外面做。这里传的是意图，`upgrade::plan` 才是真去
/// 盘上、网上核对一遍。
#[derive(Debug, Clone)]
pub struct UpgradeAsk {
    /// 这一份实例的名字（升级会复制成 `<名字>-<新版本>`）。
    pub instance: String,
    /// 目标游戏版本（官方 id）。
    pub to_game_version: String,
    /// 目标加载器种类；None = 保持纯原版。
    pub loader_kind: Option<LoaderKind>,
    /// 目标加载器版本；None = 用那一版下最新的稳定版。
    pub loader_version: Option<String>,
    /// 要带过去的条目（相对实例根目录的路径）。
    pub picks: Vec<String>,
    /// 纯原版：不装加载器，模组一个都不带。
    pub vanilla_only: bool,
}

/// 「版本升级」对话框里选的东西。
///
/// 这一张比「更改游戏版本」长得多：它要把整份计划摊开给人看，让人一件件
/// 挑要不要带过去。挑的是**相对路径**，不是下标 —— 重新扫一遍之后条目的
/// 顺序会变，下标对不上就会静默地把勾选挪到别的东西上。
pub struct UpgradeDraft {
    /// 目标游戏版本。只列比现在高的。
    pub target: String,
    /// 搜索框里的字。
    pub query: String,
    /// 目标加载器种类；None = 纯原版（原实例没有加载器时的默认）。
    pub kind: Option<LoaderKind>,
    /// 目标加载器版本；空 = 让 core 去挑那一版下最新的稳定版。
    pub loader_version: String,
    /// 这一版下已经拿到的加载器版本列表（由主界面拉回来填）。
    pub versions: Vec<LoaderVersion>,
    pub loading: bool,
    pub version_error: Option<String>,
    /// 已经拉过「哪个加载器 + 哪个版本」的列表，避免每帧重发。
    pub listed_for: Option<(Option<LoaderKind>, String)>,
    /// 盘上能带过去的条目（模组 / 存档 / 资源包 / 光影包 / 配置）。
    pub rows: Vec<CopyItem>,
    /// 勾中的那些，存相对路径的字符串。
    pub ticked: Vec<String>,
    /// 目标列表里要不要混进快照版。默认不要：快照是给试新东西的人准备的，
    /// 大部分人升级只是想要一个能好好玩下去的正式版。
    pub snapshots: bool,
    /// 「不安装加载器」。开着的时候加载器那一项锁死，模组也一个都不带。
    pub vanilla: bool,
    /// 原实例本来用的是哪种加载器。开关关掉时回到它，而不是回到「纯原版」——
    /// 玩家只是想试试不装加载器，不是想把自己的 Fabric 扔掉。
    pub base_kind: Option<LoaderKind>,
    /// 现在停在第几步（0 起）。一页只问一件事，问完点「下一步」。
    pub step: usize,
    /// 弹出动画播到哪儿了。外层 None = 还没问过，内层 None = 这一轮演完了。
    ///
    /// 不跟草稿一起出生：糊底要等一帧才抓到，卡片也是那一帧才第一次画出来。
    pub pop_at: Option<Option<theme::Clock>>,
    /// 翻页动画的起点：`(从第几页, 到第几页, 什么时候按的)`。
    ///
    /// 留着「到第几页」是为了演完之后还记得方向 —— 抹掉的话，下一次按
    /// 返回箭头会被当成第一次翻页，往左滑。
    pub slide: Option<(usize, usize, theme::Clock)>,
    /// 弹窗背后那层糊掉的界面。
    pub veil: crate::launchview::Veil,
}

/// 一共几页：目标版本 → 加载器 → 模组 → 存档等 → 确认。
pub const UPGRADE_STEPS: usize = 5;

impl UpgradeDraft {
    /// 开一张新草稿。
    ///
    /// 勾选一律**先全选**：升级的默认心态是「把我这一份原样搬上去」，
    /// 让人一件件取消，比一件件勾要少点很多下。
    pub fn new() -> Self {
        UpgradeDraft {
            target: String::new(),
            query: String::new(),
            kind: None,
            loader_version: String::new(),
            versions: Vec::new(),
            loading: false,
            version_error: None,
            listed_for: None,
            rows: Vec::new(),
            ticked: Vec::new(),
            snapshots: false,
            vanilla: false,
            base_kind: None,
            step: 0,
            // 外层 None = 还没问过：这张卡片是刚出生的，入场动画一次都还没播。
            // 写成 Some(None) 会被读成「早演完了」，沉默地从原尺寸出现。
            pop_at: None,
            slide: None,
            veil: crate::launchview::Veil::new(),
        }
    }

    /// 换成另一份已经装好的东西：勾选、候选全部重来。
    pub fn load_rows(&mut self, rows: Vec<CopyItem>) {
        self.ticked = rows
            .iter()
            .map(|row| path_key(&row.path))
            .collect();
        self.rows = rows;
    }

    /// 这个版本号要不要出现在列表里。
    pub fn matches(&self, id: &str) -> bool {
        let query = self.query.trim().to_lowercase();
        query.is_empty() || id.to_lowercase().contains(&query)
    }

    /// 加载器种类或目标版本换了：那一份版本清单就不作数了。
    ///
    /// 四处都要做同一件事，漏一处就会留下一串「上次问的、这次还挂着」的旧版本号。
    pub fn reset_loader_versions(&mut self) {
        self.versions.clear();
        self.listed_for = None;
        self.loader_version.clear();
        self.loading = false;
        self.version_error = None;
    }

    /// 这一项勾了没有。
    pub fn is_ticked(&self, key: &str) -> bool {
        self.ticked.iter().any(|one| one == key)
    }

    /// 勾上或取消。
    pub fn toggle(&mut self, key: &str) {
        match self.ticked.iter().position(|one| one == key) {
            Some(index) => {
                self.ticked.remove(index);
            }
            None => self.ticked.push(key.to_string()),
        }
    }

    /// 勾中的那些一共多少个文件、多少字节。
    pub fn picked(&self) -> (usize, u64) {
        self.rows
            .iter()
            .filter(|row| self.is_ticked(&path_key(&row.path)))
            .fold((0usize, 0u64), |(files, bytes), row| {
                (files + row.files, bytes + row.bytes)
            })
    }

    /// 能不能点「开始升级」。
    ///
    /// 目标版本必须有、且真的比现在高：core 那边也会拦一次，但按钮先灰着
    /// 比让人点完再吃一句报错舒服。
    pub fn can_go(&self, current: &str) -> bool {
        self.target_ok(current) && !self.loading
    }

    /// 目标版本填了、而且真的比现在高。
    pub fn target_ok(&self, current: &str) -> bool {
        !self.target.trim().is_empty() && aicraft_core::upgrade::is_newer(&self.target, current)
    }

    /// 这一页能不能点「下一步」。只有第一页有门槛：先挑一个更高的版本。
    /// 加载器那一页不作数 —— 纯原版也是一条正经路子，不该被按钮拦下来。
    pub fn step_ok(&self, current: &str) -> bool {
        self.step != 0 || self.target_ok(current)
    }
}

/// 这个版本还在「只列正式版」的那张表里吗。
///
/// 关掉快照开关时要拿它判断手上选中的是不是一个已经不该出现的版本。
fn release_here(official: &[crate::versions::Entry], id: &str, current: &str) -> bool {
    official.iter().any(|e| {
        e.id == id && e.kind == "release" && aicraft_core::upgrade::is_newer(&e.id, current)
    })
}

/// 勾选用的键：相对路径一律写成带 `/` 的字符串。
///
/// 盘上反斜杠和斜杠都可能有（`upgrade::candidates` 拼的是 `/`，Windows 上
/// `PathBuf` 打印出来又是反斜杠），两边统一成 `/` 才比得上。
fn path_key(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

impl Default for UpgradeDraft {
    fn default() -> Self {
        UpgradeDraft::new()
    }
}
impl State {
    /// 后台回报「校验资源」结束（`problems` 个问题）。
    ///
    /// 只有 0 个问题、并且校验的正是当前这份实例时，才在页头弹出成功提示并
    /// 返回 true。重复校验成功会把提示整个换新：内容与计时都从头开始，
    /// 旧计时不可能提前关掉新提示。有问题的情况由调用方接着弹原来的
    /// `verify_prompt` 确认框，这里不出提示，免得两层叠在一起。
    pub fn notice_verified(&mut self, version: &str, problems: usize) -> bool {
        if version != self.version {
            return false;
        }
        if problems != 0 {
            // 另一趟校验发现了问题：原来那条「资源完整」的提示不能再挂着，
            // 否则会和接下来的确认框说两套话。
            self.verify_toast = None;
            return false;
        }
        self.verify_toast = Some(VerifyToast::new());
        true
    }

    pub fn new(game_dir: &Path, version: &str) -> Self {
        let mut state = State {
            version: version.to_string(),
            mc_version: version.to_string(),
            official_id: version.to_string(),
            section: Section::Loader,
            version_path: aicraft_core::instance::version_dir(game_dir, version),
            root: game_dir.to_path_buf(),
            shared: true,
            mods: Vec::new(),
            mod_titles: Default::default(),
            slug_asks: Default::default(),
            packs: Vec::new(),
            shaderpacks: Vec::new(),
            has_shaderpacks: false,
            saves: Vec::new(),
            backups: Vec::new(),
            error: None,
            loader: None,
            loader_open: None,
            loader_versions: Vec::new(),
            loader_loading: false,
            loader_error: None,
            loader_for: None,
            pending_delete: None,
            missing_parent: None,
            updates: Vec::new(),
            update_busy: None,
            update_notice: None,
            verify_toast: None,
            update_pick: None,
            game: aicraft_core::instancecfg::load(game_dir, version),
            export: None,
            exporting: None,
            export_notice: None,
            change_game: None,
            upgrade: None,
            mod_info: None,
            info_ask: None,
            info_pending: None,
            info_rect: None,
            info_scrolled: false,
            head_at: Some(theme::Clock::new()),
            reveal_at: Some(theme::Clock::new()),
            nav_enter: theme::NavTween::starting(NAV_ENTER_FROM, NAV_SETTLED),
            from_home: false,
            more_open: false,
        };
        state.refresh_identity(game_dir);
        state.reload(game_dir);
        state
    }

    /// 认出「挂在哪个原版上」与「装了什么加载器」。只读清单，不动磁盘。
    pub fn refresh_identity(&mut self, game_dir: &Path) {
        // 只读这一份自己的清单，不去追整条继承链：父版本可能压根没装，
        // 那时链会解析失败，但我们仍然需要知道「它挂在哪个原版上」。
        let json_path = aicraft_core::instance::version_dir(game_dir, &self.version)
            .join(format!("{}.json", self.version));
        if let Ok(text) = std::fs::read_to_string(&json_path)
            && let Ok(raw) = aicraft_core::version::parse_version(&text) {
            // 优先信 `inheritsFrom`：那是我自己装的实例，父版本号写得明明白白。
            // 别的启动器常常不写它（PCL 把实例当独立版本），这时只能从
            // 清单内容里推——`--fml.mcVersion`、Fabric 的 intermediary、
            // 再不行才从 id 里挑版本号（`1.20.1-Fabric` → `1.20.1`）。
            self.mc_version = match raw.inherits_from.clone() {
                Some(parent) => parent,
                None => aicraft_core::loader::detect_game_version(&text)
                    .unwrap_or_else(|| raw.id.clone()),
            };
        }
        self.official_id = aicraft_core::install::instance_official_id(game_dir, &self.version)
            .unwrap_or_else(|| self.version.clone());
        self.loader = aicraft_core::loader::detect_installed(game_dir, &self.version);
        // 只有「声明了父版本、父版本又不在盘上」才真的启动不了。
        // 父版本好好装着的实例一切正常，别在界面上为它多开一张卡片。
        self.missing_parent = aicraft_core::version::missing_parent(game_dir, &self.version);
    }

    /// 重新扫磁盘上的模组、资源包、存档。
    pub fn reload(&mut self, game_dir: &Path) {
        let mode = aicraft_core::instance::detect_mode(game_dir, &self.version);
        self.shared = mode == aicraft_core::instance::InstanceMode::Shared;
        // 共享模式下东西都在 `.minecraft` 根目录里，这里是只读视角：
        // 列出来是为了让玩家知道「你加的模组在别处」，删的时候会提醒。
        self.root = aicraft_core::instance::game_dir_for(game_dir, &self.version, mode);

        // 禁用的模组也列（文件名带 `.disabled`）：玩家装过它，只是这一趟不加载。
        // 从列表里藏掉会让人以为没装，然后去重新下一份 —— 那就变成两个了。
        // 重扫之后列表里可能是另一批文件了，气泡指的那一行未必还在。
        self.mod_info = None;
        self.info_pending = None;
        self.info_rect = None;
        self.info_scrolled = false;
        let mut mods = instance::list_mods(&self.root.join("mods"));
        // 名字得问 jar 自己：文件名是作者随手起的（`sodium-fabric-0.5.0`），
        // jar 里那句 `"name"` 才是它认的名字。列表每帧都画，所以在这里
        // 一次算完，画的时候只查表。
        self.mod_titles = mods
            .iter()
            .map(|item| (item.path.clone(), mod_title(item)))
            .collect();
        // 模组按名字排，不按修改时间：玩家找的是「那个模组」，不是「最近动过
        // 的那个」。名字就取上面那张表里的，也就是画在第一行的那串 —— 排出来
        // 的顺序和眼睛看到的对得上。大小写不计，同名的按路径定序，结果稳定。
        mods.sort_by_cached_key(|item| {
            let title = self.mod_titles.get(&item.path).cloned().unwrap_or_default();
            (title.to_lowercase(), item.path.clone())
        });
        // 顺手把「还认不出」的那些排给后台：气泡里的 Modrinth 链接要的是
        // 短名，而 jar 里的 id 常常不是它（见 `modslug`）。认过的就不再排，
        // 所以每个 jar 的指纹一辈子只算一次。
        self.slug_asks.clear();
        for item in &mods {
            if resolved_project(item).is_some() {
                continue;
            }
            let ask = ask_of(item);
            if !asked_before(&ask) {
                self.slug_asks.insert(item.path.clone(), ask);
            }
        }
        self.mods = mods;
        self.packs = instance::list_packs(&self.root.join("resourcepacks"));
        // 光影包先看目录在不在：原版不建它，玩家装了 Iris / Oculus 之后才会有。
        // 判据是**目录在不在**，不是里头有没有包 —— 空目录也该让人点进去放东西。
        let shader_dir = self.root.join("shaderpacks");
        self.has_shaderpacks = shader_dir.is_dir();
        self.shaderpacks = if self.has_shaderpacks {
            instance::list_shaderpacks(&shader_dir)
        } else {
            Vec::new()
        };

        self.saves = instance::list_dirs(&self.root.join("saves"));
        // 备份跟着实例走（versions/<实例>/backups），跟共享/隔离无关：
        // 共享模式下这个目录照样长在实例自己身上。
        self.backups = instance::list_files(&self.version_path.join("backups"), &["zip"]);
        // 备份被删光了、或者本来就没有：这一栏不该继续留在界面上，
        // 否则玩家会盯着一份空列表发愣。
        if self.section == Section::Backups && self.backups.is_empty() {
            self.section = Section::Loader;
        }
        // 光影包目录没了（换了客户端、把 shaderpacks 删了）同理：
        // 页面上不该留一个已经点不进去的空壳。
        if self.section == Section::ShaderPacks && !self.has_shaderpacks {
            self.section = Section::Loader;
        }
        // 重扫之后列表是另一批东西了，逐行进场从头再来一遍；标题没换，
        // 页头就不必重播。
        self.reveal_at = Some(theme::Clock::new());
        self.error = None;
    }

    pub fn set_loader_versions(
        &mut self,
        kind: LoaderKind,
        mc_version: String,
        list: Vec<LoaderVersion>,
    ) {
        if self.loader_open == Some(kind) && mc_version == self.mc_version {
            self.loader_for = Some((kind, mc_version));
            self.loader_versions = list;
        }
        self.loader_loading = false;
        self.loader_error = None;
    }

    /// 这个加载器的列表拿过了没有（没有就该去要一次）。
    pub fn loader_is_fresh(&self, kind: LoaderKind) -> bool {
        matches!(&self.loader_for, Some((cached, mc)) if *cached == kind && *mc == self.mc_version)
    }

    pub fn fail_loader_versions(&mut self, message: String) {
        self.loader_loading = false;
        self.loader_error = Some(message);
    }

    /// 收下升级对话框要的那份加载器版本清单。
    ///
    /// 对话框可能已经被关掉了：那种时候只把 `loading` 抹平，别把清单塞进
    /// 一个不存在的草稿里。
    pub fn set_upgrade_versions(
        &mut self,
        kind: LoaderKind,
        mc_version: String,
        list: Vec<LoaderVersion>,
    ) {
        if let Some(draft) = self.upgrade.as_mut() {
            draft.loading = false;
            draft.version_error = None;
            if draft.kind == Some(kind) && draft.target == mc_version {
                draft.listed_for = Some((Some(kind), mc_version));
                // 列表是从新到旧排的（各家的解析器都排过一遍），第一项就是最新一版。
                // 没有「让程序自己挑」那一行之后，默认值得显式落到第一项上，
                // 否则列表摆着一列版本、一个都没选中，看着像是哪一步漏了。
                if draft.loader_version.is_empty() && let Some(first) = list.first() {
                    draft.loader_version = first.version.clone();
                }
                draft.versions = list;
            }
        }
    }

    /// 加载器版本没拿到：只在对话框还开着、问的还是那一版时写进草稿。
    pub fn fail_upgrade_versions(&mut self, kind: LoaderKind, mc_version: String, message: String) {
        if let Some(draft) = self.upgrade.as_mut()
            && draft.kind == Some(kind)
            && draft.target == mc_version
        {
            draft.loading = false;
            // 失败也要记一笔「问过了」：不记的话下一帧条件又成立，
            // 对话框开着就会一直重发同一个请求。
            draft.listed_for = Some((Some(kind), mc_version.clone()));
            draft.version_error = Some(message);
        }
    }

    /// 打开版本升级对话框：把盘上能带过去的东西先摆出来。
    ///
    /// 只读盘，不问网络 —— 打开对话框不该等一个请求。加载器版本那一栏
    /// 等玩家真的选了版本和种类，再交给主界面去拉。
    pub fn start_upgrade(&mut self, game_dir: &Path) {
        self.upgrade = Some(upgrade_draft_for(self, game_dir));
    }

    /// 收下「检查更新」的结果。
    pub fn set_updates(&mut self, list: Vec<Check>) {
        self.update_busy = None;
        // 认得出且有新版的算「可以更新」，其余不进结果，免得界面上多一批
        // 说「你不用动」的行。
        self.updates = list.into_iter().filter(|c| c.is_update()).collect();
        self.update_notice = Some(if self.updates.is_empty() {
            ("检查完成：模组均为最新版本".to_string(), true)
        } else {
            (format!("{} 个模组存在新版本", self.updates.len()), true)
        });
    }

    /// 这个 jar 有没有待更新版本。
    pub fn pending_update(&self, path: &Path) -> Option<&Check> {
        self.updates.iter().find(|c| c.path == path)
    }

    /// 这个分区里有多少条，用于左侧导航后面的计数。
    pub fn count(&self, section: Section) -> usize {
        match section {
            Section::Loader => usize::from(self.loader.is_some()),
            Section::Game => 0,
            Section::Mods => self.mods.len(),
            Section::ResourcePacks => self.packs.len(),
            Section::ShaderPacks => self.shaderpacks.len(),
            Section::Saves => self.saves.len(),
            Section::Backups => self.backups.len(),
        }
    }

    /// 这一栏现在该不该出现在左边。
    ///
    /// 两栏是有条件的：备份看里头有没有东西，光影包看那个目录在不在。
    pub fn shows(&self, section: Section) -> bool {
        match section {
            // 空着的一格只会让人去点一下看看是什么。
            Section::Backups => !self.backups.is_empty(),
            // 目录在就说明玩家装了光影，哪怕里头还空着也该让他点进去放东西。
            Section::ShaderPacks => self.has_shaderpacks,
            _ => true,
        }
    }
}

/// 「浏览更多」里的一行。
struct MoreRow {
    /// 界面上看得见的那几个字。
    label: &'static str,
    /// 要打开的目录；`None` 表示它现在不在盘上 —— 这一行照画，只是灰着。
    dir: Option<PathBuf>,
    /// 操作日志里那句话的前半截，后面接目标路径。
    ///
    /// 单独写一份而不是拿 `label` 拼：前两项的文案是「游戏日志」/「崩溃日志」，
    /// 日志里一直写作「打开日志目录」/「打开崩溃日志目录」，那两句已经在玩家
    /// 的操作日志里出现过，不能因为这次加了新入口就跟着变。
    audit: &'static str,
}

/// 「浏览更多」展开之后那五行，从上到下。
///
/// 五处都从 `run_dir`（游戏真正写东西的地方）算：隔离实例是 `versions/<名字>`，
/// 共享模式是 `.minecraft` 根，两边底下都是同一套 `logs/`、`crash-reports/`、
/// `config/`、`screenshots/`。顺序是「先查问题、再找东西」：日志两项在前
/// （原来就在那儿），游戏目录、配置文件、游戏截图接在后面。
///
/// 只问不建：目录不在就返回 `None`，交给界面灰着。这个函数每帧都会被调一次，
/// 顺手建目录等于玩家什么都没点，盘上就多出两个空文件夹。
fn more_rows(run_dir: &Path) -> [MoreRow; 5] {
    [
        MoreRow {
            label: "游戏日志",
            dir: crate::game_log_dir(run_dir),
            audit: "管理页：打开日志目录",
        },
        MoreRow {
            label: "崩溃日志",
            dir: crate::game_crash_dir(run_dir),
            audit: "管理页：打开崩溃日志目录",
        },
        MoreRow {
            label: "游戏目录",
            dir: crate::game_root_dir(run_dir),
            audit: "管理页：打开游戏目录",
        },
        MoreRow {
            label: "配置文件",
            dir: crate::game_config_dir(run_dir),
            audit: "管理页：打开配置文件目录",
        },
        MoreRow {
            label: "游戏截图",
            dir: crate::game_screens_dir(run_dir),
            audit: "管理页：打开游戏截图目录",
        },
    ]
}

/// 画「浏览更多」里的一行，点着了把目标目录交出去。
fn folder_row(ui: &mut egui::Ui, row: &MoreRow) -> Option<PathBuf> {
    let clicked = theme::nav_action_sub(ui, row.label, row.dir.is_some(), true).clicked();
    // 灰着的时候 `nav_action_sub` 只给 hover 响应，本来点不着；这里再挡一道，
    // 免得将来换成别的控件之后，`None` 被当成「打开当前目录」。
    let dir = row.dir.as_ref()?;
    if !clicked {
        return None;
    }
    aicraft_core::audit::detail(format!("{} {}", row.audit, dir.display()));
    Some(dir.clone())
}

/// 左栏最底下那组「浏览更多」：一个可以展开的头，底下五项直接开资源管理器。
///
/// 它不是分区 —— 点这几项不换页，页号还停在原来那一栏上，所以状态跟
/// `section` 分开记（`State::more_open`）。展开 / 收起交给 `CollapsingState`：
/// 它自带 openness 补间，也会记住上一次完全展开时的高度，逐帧裁出正在长
/// 出来的那一截，不用自己算。
///
/// 返回「这一帧是不是正在展开或收起」——调用方据此请求重绘，把动画推完。
fn more_group(ui: &mut egui::Ui, state: &mut State, action: &mut Option<Action>) -> bool {
    let id = egui::Id::unique(egui::IdSalt::new("manage-more"));
    let mut collapsing =
        egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false);
    if collapsing.is_open() != state.more_open {
        // 点击与状态谁先谁后都可能：这里统一让状态说话，动画自己跟上。
        collapsing.set_open(state.more_open);
    }
    let openness = collapsing.openness(ui.ctx());

    // 头像一行：箭头 + 「浏览更多」。整行都能点，不用非得戳中那颗小箭头。
    let (rect, response) =
        ui.allocate_exact_size(egui::Vec2::new(ui.available_width(), 34.0), egui::Sense::click());
    // 悬停底色 120ms 淡进来，字色也跟着一起走。
    let hot = theme::hover_t(ui.ctx(), response.id.with("hover"), response.hovered());
    if hot > 0.0 {
        ui.painter().rect_filled(
            rect,
            egui::CornerRadius::same(theme::RADIUS_CONTROL),
            theme::hover_fill(egui::Color32::TRANSPARENT, theme::CARD_HOVER, hot),
        );
    }
    let color = if hot > 0.0 {
        theme::accent_strong()
    } else {
        theme::TEXT_WEAK
    };
    // 箭头和字当成一整块摆到中间：这一栏所有行都围着中轴排，
    // 只有它左边多一颗箭头，仍按顶格放就会比别的行更靠左。
    let label = ui.painter().layout_no_wrap(
        "浏览更多".to_owned(),
        egui::FontId::new(13.0, egui::FontFamily::Proportional),
        color,
    );
    const ARROW_REACH: f32 = 3.6;
    const ARROW_GAP: f32 = 8.0;
    let block = ARROW_REACH * 2.0 + ARROW_GAP + label.size().x;
    let arrow_x = rect.center().x - block * 0.5 + ARROW_REACH;
    theme::chevron_glyph(
        ui.painter(),
        egui::Pos2::new(arrow_x, rect.center().y),
        openness,
        color,
    );
    ui.painter().galley(
        egui::Pos2::new(
            arrow_x + ARROW_REACH + ARROW_GAP,
            rect.center().y - label.size().y * 0.5,
        ),
        label,
        color,
    );
    if response.clicked() {
        state.more_open = !state.more_open;
    }

    // 五处目录都按「游戏真正会写进去的地方」算，跟版本列表那张卡片同一套判断。
    // 每帧现算、不缓存：玩家可能在游戏里刚截了图，切回来这一项就该能点了。
    let run_dir = state.root.clone();
    let rows = more_rows(&run_dir);

    let running = openness > 0.0;
    if running {
        collapsing.show_body_unindented(ui, |ui| {
            ui.add_space(4.0);
            for (index, row) in rows.iter().enumerate() {
                if index > 0 {
                    ui.add_space(2.0);
                }
                if let Some(dir) = folder_row(ui, row) {
                    *action = Some(Action::OpenFolder(dir));
                }
            }
        });
    } else {
        collapsing.store(ui.ctx());
    }

    (state.more_open && openness < 1.0) || (!state.more_open && openness > 0.0)
}

/// 这一帧管理页左栏的形态：新进来的第一帧宽 146（主界面导航的宽度）、
/// 内容完全透明；之后在 [`theme::NAV_WIDTH_SECS`] 内栏宽长到本页的 178，
/// 文字同步淡入到完全可见。
///
/// 抽出来是为了让测试直接盯住「起点、终点、关动画直接到终态」，
/// 不用把整页画一遍。
fn nav_entering_now(state: &mut State, animate: bool, ctx: &egui::Context) -> theme::NavShape {
    state.nav_enter.shape(animate, ctx)
}

/// 左栏这一刻的宽度（不推进时钟）。
///
/// 离开管理页时主界面导航要从这个宽度接着往回收：若管理页刚进来、还在
/// 146 → 178 的长途中就被叫回，起点就是此刻的宽度，不会先跳回 178。
pub(crate) fn nav_width_now(state: &State) -> f32 {
    state.nav_enter.current().width
}

/// 画整页。调用方保证当前处于「管理」状态。
#[allow(clippy::too_many_arguments)]
pub fn page(
    ui: &mut egui::Ui,
    state: &mut State,
    game_dir: &Path,
    settings: &aicraft_core::settings::Settings,
    java: &mut crate::settings::JavaScan,
    icons: &mut crate::icons::Cache,
    official: &[crate::versions::Entry],
    // 官方版本清单是否正在路上。空列表分两种：还在取，和取失败了 ——
    // 前者该转圈，后者该说「请稍后重试」。
    listing: bool,
    busy: bool,
) -> Option<Action> {
    let mut action = None;

    // 左栏从主界面导航的宽度（146）过渡到本页的宽度（178）：点进管理页的
    // 那一瞬，两边的左栏正好一样宽，多出来的 32px 是缓缓长出来的；
    // 栏里的文字跟着同一条时间轴淡入，不再是下一帧就整块换掉。
    // 动画关着时直接给终态；演完（或槽本来就是 None）也直接给终态。
    let nav_in = nav_entering_now(state, settings.animate_ui, ui.ctx());

    egui::Panel::left("manage-nav")
        .exact_size(nav_in.width)
        // 固定宽度，别让右边缘出现左右调整光标（布局只按这一帧的宽度算）。
        .resizable(false)
        .show_separator_line(false)
        .frame(
            egui::Frame::NONE
                .fill(theme::panel())
                .inner_margin(egui::Margin::symmetric(12, 14)),
        )
        .show(ui, |ui| {
            // 只淡内容（返回键、标题、版本号、页签、「浏览更多」）：底板是
            // Panel 的 Frame 在外层 `panel_ui` 上画的，不受这一句影响，
            // 所以左栏始终是实心的一整块，淡的只是上面的字与控件。
            // `set_opacity` 只乘颜色、不动交互，淡入期间照样点得到。
            // 起步帧是 0：字还没画出来（Painter 直接把图形收成 Noop），
            // 不会出现「先闪一下再淡入」。
            ui.set_opacity(nav_in.content_alpha);
            // 顶上一行：返回贴左，标题压在中轴上 —— 下面每一行都围着
            // 中轴排，标题要是不在，整列看着就缺了个头。
            //
            // 不用 `horizontal`：那样标题只能排在返回右边，到不了正中间。
            // 先占下整行，再把按钮放到左端、标题画在行心。
            let (row, _) = ui.allocate_exact_size(
                egui::Vec2::new(ui.available_width(), 26.0),
                egui::Sense::hover(),
            );
            // 返回只留一颗箭头、外面带框：这一栏只有 154 宽，
            // 写全「‹ 返回」会一路顶到中轴，跟居中的标题撞在一起。
            // 意思交给悬停提示补上。
            //
            // 整块放进「就是那一行」的子 Ui 里，按钮才不会另起一行 ——
            // 直接在父 Ui 上 allocate，光标已经走过这一行了。
            ui.scope_builder(egui::UiBuilder::new().max_rect(row), |ui| {
                let back = ui
                    .scope_builder(
                        egui::UiBuilder::new().max_rect(egui::Rect::from_center_size(
                            egui::Pos2::new(row.left() + 15.0, row.center().y),
                            egui::Vec2::new(30.0, 24.0),
                        )),
                        theme::back_button,
                    )
                    .inner;
                if back.clicked() {
                    action = Some(Action::Close);
                }
            });
            // 字号比页签大一号，颜色仍用那支淡灰：它是这一栏的名字，
            // 不需要靠深色去抢注意。
            let title = egui::WidgetText::from(
                egui::RichText::new("管理")
                    .size(16.0)
                    .strong()
                    .color(theme::TEXT_WEAK),
            )
            .into_galley(
                ui,
                Some(egui::TextWrapMode::Extend),
                f32::INFINITY,
                egui::TextStyle::Body,
            );
            ui.painter().galley(
                egui::Pos2::new(
                    row.center().x - title.size().x * 0.5,
                    row.center().y - title.size().y * 0.5,
                ),
                title,
                theme::TEXT_WEAK,
            );
            // 整栏能滚：窗口矮的时候分区多了也不至于把最底下那组
            // 「浏览更多」挤出可视区。间距收得比别处紧一点，正常窗口高度下
            // 一屏刚好放得下，不用滚。
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    // 侧栏本来就窄，行距比正文紧一点：这样 620 高的窗口里
                    // 展开「浏览更多」也能把两项都露出来。
                    ui.spacing_mut().item_spacing.y = 4.0;
                    ui.add_space(6.0);
                    // 这一栏从上到下都围着中轴排：版本号和下面那些页签
                    // 要是各用一套对齐，整列看着就像被谁从左边推歪了。
                    ui.vertical_centered(|ui| {
                        ui.label(egui::RichText::new(&state.version).size(15.0).strong());
                    });
                    ui.add_space(10.0);

                    let highlight = theme::NavHighlight::begin(ui);
                    for section in Section::ALL {
                        // 没有备份就不摆这一栏：空着的一格只会让人去点一下看看是什么。
                        if !state.shows(section) {
                            continue;
                        }
                        let selected = state.section == section;
                        let count = state.count(section);
                        let text = if section.has_files() {
                            format!("{}  {}", section.label(), count)
                        } else {
                            section.label().to_string()
                        };
                        let response = theme::nav_item(ui, &text, selected, true);
                        highlight.row(response.rect, selected);
                        if response.clicked() && state.section != section {
                            state.section = section;
                            // 换了一栏等于换了一页：标题重新从右边进来，列表再一条条
                            // 浮上来。跟「资源下载」切类别时重播页头是同一个道理。
                            state.head_at = Some(theme::Clock::new());
                            state.reveal_at = Some(theme::Clock::new());
                        }
                        ui.add_space(2.0);
                    }

                    // 最底下一组：不换页，只把磁盘上两处地方摆出来。
                    ui.add_space(6.0);
                    if more_group(ui, state, &mut action) {
                        // 展开了就重排一次：底下那两行是刚长出来的，
                        // 不给它机会量高度，收起时动画会从 0 跳到正确值。
                        ui.ctx().request_repaint();
                    }

                    highlight.finish(
                        ui,
                        egui::Id::unique(egui::IdSalt::new("manage-nav-highlight")),
                        settings.animate_ui,
                    );
                });
        });

    let central = egui::CentralPanel::default()
        .frame(
            egui::Frame::NONE
                .fill(theme::bg_bottom())
                .inner_margin(egui::Margin::symmetric(22, 18)),
        )
        .show(ui, |ui| {
            // 页头落位的进度与列表逐行进场各算各的：标题先落位，行再一条条
            // 从下面浮上来，跟「下载版本」那一页是同一个节奏。
            let head = theme::head_elapsed(&mut state.head_at, settings.animate_ui, ui.ctx());
            // 这一页没有卡片，只挪那行字本身。
            let drop = theme::drop_progress(head);
            let head_action = theme::title_drop(ui, drop, |ui| header_row(ui, state, busy));
            if let Some(next) = head_action {
                action = Some(next);
            }
            ui.add_space(10.0);
            // 每一栏的内容都排队进场：文件列表逐行浮上来，概览和游戏设置的
            // 卡片也按同样的节奏一张张浮上来，不再是标题落完、底下直接砸在眼前。
            let reveal = theme::row_reveal_elapsed(
                &mut state.reveal_at,
                settings.animate_ui,
                ui.ctx(),
                theme::ROW_REVEAL_DELAY,
            );

            match state.section {
                Section::Loader => {
                    if let Some(next) = loader_section(ui, state, game_dir, busy, reveal) {
                        action = Some(next);
                    }
                }
                Section::Game => {
                    // 窗口只有 620 高，这一栏的控件叠起来比它长：套一层滚动，
                    // 否则「保存」会掉到看不见的地方（还点不到）。
                    egui::ScrollArea::vertical()
                        .id_salt("manage-game")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            if let Some(next) =
                                game_section(ui, state, game_dir, settings, java, busy, reveal)
                            {
                                action = Some(next);
                            }
                        });
                }
                Section::Mods => {
                    if let Some(next) = item_list(
                        ui,
                        state,
                        &state.mods.clone(),
                        "尚无模组。将 .jar 文件放入此文件夹后即会显示在此处。",
                        icons,
                        Rows {
                            look: Look::Mod,
                            reveal,
                            busy,
                        },
                    ) {
                        action = Some(next);
                    }
                }
                Section::ResourcePacks => {
                    if let Some(next) = item_list(
                        ui,
                        state,
                        &state.packs.clone(),
                        "尚无资源包。将 .zip 文件或解压后的文件夹放入此文件夹后即会显示在此处。",
                        icons,
                        Rows {
                            look: Look::Pack,
                            reveal,
                            busy,
                        },
                    ) {
                        action = Some(next);
                    }
                }
                Section::ShaderPacks => {
                    if let Some(next) = item_list(
                        ui,
                        state,
                        &state.shaderpacks.clone(),
                        "尚无光影包。将 .zip 文件或解压后的文件夹放入此文件夹，进入游戏后在「视频设置 → 光影」中选择。",
                        icons,
                        Rows {
                            look: Look::Shader,
                            reveal,
                            busy,
                        },
                    ) {
                        action = Some(next);
                    }
                }
                Section::Saves => {
                    if let Some(next) = item_list(
                        ui,
                        state,
                        &state.saves.clone(),
                        "尚无存档。在游戏中保存一次，或将其他存档文件夹放入此文件夹。",
                        icons,
                        Rows {
                            look: Look::Save,
                            reveal,
                            busy,
                        },
                    ) {
                        action = Some(next);
                    }
                }
                Section::Backups => {
                    if let Some(next) = item_list(
                        ui,
                        state,
                        &state.backups.clone(),
                        "尚无备份。在游戏中保存过一次世界后，备份会显示在此处。",
                        icons,
                        Rows {
                            look: Look::Save,
                            reveal,
                            busy,
                        },
                    ) {
                        action = Some(next);
                    }
                }
            }
        });

    if let Some(next) = update_dialog(ui.ctx(), state, busy) {
        action = Some(next);
    }
    if let Some(next) = confirm_delete(ui.ctx(), state, busy) {
        action = Some(next);
    }
    if let Some(next) = export_dialog(ui.ctx(), state, busy) {
        action = Some(next);
    }
    if let Some(next) = change_game_dialog(ui.ctx(), state, official, listing, busy) {
        action = Some(next);
    }
    if let Some(next) = upgrade_dialog(ui.ctx(), state, official, listing, busy) {
        action = Some(next);
    }
    if let Some(next) = mod_info_popup(ui.ctx(), state) {
        action = Some(next);
    }
    // 提示画在所有浮层之后：它不接点击（`interactable(false)`），只负责让人看见。
    // 位置取右侧内容区（`central.response.rect`）：横向随窗口宽窄自适应，
    // 纵向贴着内容区顶沿，换分栏时不动。
    verify_toast(ui.ctx(), &mut state.verify_toast, central.response.rect, settings.animate_ui);
    action
}

/// 在管理页右侧内容区顶部画出「校验完成，资源完整」提示；返回这一帧是否画了。
///
/// 位置固定在右侧内容区的同一处（与「概览」等页标题同一水平行、标题右侧的空白
/// 处、第一张卡片上方），不随分栏变化。整块是一枚 `Foreground` 层的 `Area`：
/// `interactable(false)` 让点击与滚轮全部穿过去，不会挡住下面任何按钮；
/// `pivot(CENTER_TOP)` 让传入坐标就是提示框的上沿中点（位置不随 Area 量到的
/// 高度变化而上下漂）。
///
/// 计时：起点由 [`VerifyToast::elapsed`] 在第一帧钉住，之后不因重画、切分栏而重置；
/// 到期后把 `toast` 清成 `None`，之后不再建 `Area`、也不再请求重绘。
fn verify_toast(
    ctx: &egui::Context,
    toast: &mut Option<VerifyToast>,
    anchor: egui::Rect,
    animate: bool,
) -> bool {
    let Some(active) = toast.as_mut() else {
        return false;
    };
    let now = ctx.input(|i| i.time);
    let elapsed = active.elapsed(now);
    let frame = verify_toast_frame(elapsed, animate);
    if !frame.visible {
        *toast = None;
        return false;
    }
    // 重绘驱动：动画开着时每帧都要醒着（淡入、停留后按时淡出）；
    // 关着动画时只在到期那一刻叫醒一次，不必空转。
    if animate {
        ctx.request_repaint();
    } else {
        let left = (VERIFY_TOAST_SECS - elapsed).max(0.0) as f64;
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(left));
    }
    let top = egui::pos2(
        anchor.center().x - VERIFY_TOAST_SHIFT_LEFT,
        anchor.top() + VERIFY_TOAST_TOP + frame.rise,
    );
    egui::Area::new(egui::Id::unique("manage-verify-toast"))
        .order(egui::Order::Foreground)
        .interactable(false)
        .movable(false)
        .fixed_pos(top)
        .pivot(egui::Align2::CENTER_TOP)
        .constrain(true)
        .fade_in(false)
        .show(ctx, |ui| {
            ui.set_opacity(frame.alpha);
            egui::Frame::NONE
                .fill(theme::card_fill())
                .stroke(egui::Stroke::new(1.0, theme::BORDER))
                .corner_radius(egui::CornerRadius::same(theme::RADIUS_CONTROL))
                .inner_margin(egui::Margin::symmetric(14, 8))
                .shadow(egui::epaint::Shadow {
                    offset: [0, 2],
                    blur: 10,
                    spread: 0,
                    color: egui::Color32::from_black_alpha(14),
                })
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        verify_toast_check(ui);
                        ui.label(
                            egui::RichText::new(VERIFY_TOAST_TEXT)
                                .size(13.0)
                                .strong()
                                .color(theme::TEXT),
                        );
                    });
                });
        });
    true
}

/// 提示前那枚小对勾：浅绿圆底 + 强调色的一笔勾。
///
/// 自己画而不用「✓」字符：不依赖字体里有没有这个符号，换字体也不会变方框。
fn verify_toast_check(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::hover());
    let painter = ui.painter();
    let c = rect.center();
    painter.circle_filled(c, 8.0, theme::accent_soft());
    painter.add(egui::Shape::line(
        vec![
            c + egui::vec2(-3.4, 0.1),
            c + egui::vec2(-1.0, 2.5),
            c + egui::vec2(3.6, -2.4),
        ],
        egui::Stroke::new(1.7, theme::accent_strong()),
    ));
}

/// 每页顶上那一条：标题 + 目录 + 刷新 / 打开文件夹。
fn header_row(ui: &mut egui::Ui, state: &mut State, busy: bool) -> Option<Action> {
    let mut action = None;
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(match state.section {
                Section::Loader => "概览",
                Section::Game => "游戏设置",
                Section::Mods => "模组列表",
                Section::ResourcePacks => "资源包列表",
                Section::ShaderPacks => "光影包列表",
                Section::Saves => "存档列表",
                Section::Backups => "备份列表",
            })
            .size(17.0)
            .strong(),
        );
        if state.section.has_files() {
            if theme::refresh_button(ui, !busy).clicked() {
                action = Some(Action::Reload);
            }
            ui.label(
                egui::RichText::new(format!("共 {} 个", state.count(state.section)))
                    .size(11.0)
                    .color(theme::TEXT_FAINT),
            );
            // 模组页多说一句「有几个停着」：光看行尾那几颗开关，
            // 一列扫下来很难立刻答出「这一份现在实际跑几个模组」。
            if state.section == Section::Mods {
                let off = state
                    .mods
                    .iter()
                    .filter(|item| aicraft_core::instance::is_disabled(&item.path))
                    .count();
                if off > 0 {
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(format!("已停用 {}", off))
                            .size(11.0)
                            .color(theme::TEXT_FAINT),
                    );
                }
            }
        }
        // 进行中的检查/更新不再在页头画内联转圈与文字：进度与速度由悬浮任务窗口
        // （最小化后是左下角徽标）呈现，页头只在有结果/取消提示时显示一行 `update_notice`。
        // `state.update_busy` 仍保留，用来禁用「检查更新 / 全部更新」并在收尾时清空。
        if let Some((text, ok)) = &state.update_notice {
            ui.add_space(8.0);
            ui.label(egui::RichText::new(text).size(11.0).color(if *ok {
                theme::accent_strong()
            } else {
                theme::DANGER
            }));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if state.section.has_files()
                && theme::small_ghost_button(ui, "打开文件夹", !busy, 92.0).clicked()
            {
                action = Some(Action::OpenFolder(section_dir(state, state.section)));
            }
            // 更新相关的键跟「打开文件夹」排在同一行末尾：它们改的是这整份
            // 目录里所有模组，不是某一行。只有模组能更新 —— 资源包和存档在
            // Modrinth 上没有「同一个东西的下一版」这回事，挂上去只会点了没反应。
            if state.section == Section::Mods {
                let can_check = !busy && state.update_busy.is_none() && !state.mods.is_empty();
                ui.add_space(6.0);
                if theme::small_ghost_button(ui, "检查更新", can_check, 80.0).clicked()
                {
                    action = Some(Action::CheckUpdates);
                }
                // 找新模组和查更新是两件事：这颗键把玩家送去资源下载页，
                // 那一页的「安装到 / 版本 / 加载器」都按这一份实例预先设好。
                ui.add_space(6.0);
                if theme::small_ghost_button(ui, "下载模组", !busy, 80.0).clicked()
                {
                    action = Some(Action::DownloadMods {
                        instance: state.version.clone(),
                        game_version: state.mc_version.clone(),
                        loader: state.loader.as_ref().map(|(kind, _)| *kind),
                    });
                }
                if !state.updates.is_empty() {
                    ui.add_space(6.0);
                    let label = format!("全部更新（{}）", state.updates.len());
                    if theme::small_ghost_button(ui, &label, can_check, 104.0).clicked()
                    {
                        // 默认全勾上：既然按了「全部更新」，多半就是想全要；
                        // 不想动的那几个当场取消勾选就行。
                        state.update_pick =
                            Some(state.updates.iter().map(|c| c.path.clone()).collect());
                    }
                }
            }
        });
    });

    if state.section.has_files() {
        let dir = section_dir(state, state.section);
        ui.label(
            egui::RichText::new(dir.display().to_string())
                .size(10.5)
                .color(theme::TEXT_WEAK),
        );
        if state.shared {
            ui.label(
                egui::RichText::new("此版本使用共享目录：这里的文件与 .minecraft 根目录共用，改动会影响所有共享版本。")
                    .size(10.5)
                    .color(theme::WARN),
            );
        }
    }
    action
}

fn sub_dir_name(section: Section) -> &'static str {
    match section {
        Section::Loader | Section::Game => "",
        Section::Mods => "mods",
        Section::ResourcePacks => "resourcepacks",
        Section::ShaderPacks => "shaderpacks",
        Section::Saves => "saves",
        Section::Backups => "backups",
    }
}

/// 这一栏对应的磁盘目录。
///
/// 备份是唯一不跟着游戏目录走的：它长在实例自己身上，共享模式下也一样。
fn section_dir(state: &State, section: Section) -> PathBuf {
    match section {
        Section::Backups => state.version_path.join("backups"),
        _ => state.root.join(sub_dir_name(section)),
    }
}

/// 图标那一格连同它后面的空隙有多宽。
///
/// 没有图标的行要留出同样的宽度，文字才跟别的行对得齐。
const ICON_SLOT_WIDTH: f32 = 40.0 + 11.0;

/// 列表：一行一个条目，右边是「打开」与「删除」。
/// 模组名前面那一枚图标的位置。
///
/// 还没取到就画一块圆角灰底：先在列表里占住位子，等图像到了直接换上去，
/// 免得整行文字左右横跳。取不到（jar 里没图标）时同样留这块灰底 ——
/// 一列参差不齐的缩进比一片灰块更难看。
fn icon_slot(ui: &mut egui::Ui, icons: &mut crate::icons::Cache, key: &str, ready: bool) {
    // 40px：模组的图标本身就是这些图标包的名片（REI 的 9 格、architectury 的
    // 铁砧、Sodium 的草方块），26px 时只能看出「这里有个东西」。
    // 图标走 64px 纹理，缩到 40 也不糊。
    const SIZE: f32 = 40.0;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(SIZE, SIZE), egui::Sense::hover());
    match (ready, icons.texture(key)) {
        (true, Some(texture)) => {
            egui::Image::from_texture(texture)
                .corner_radius(egui::CornerRadius::same(theme::RADIUS_CONTROL))
                .paint_at(ui, rect);
        }
        _ => {
            let painter = ui.painter();
            painter.rect_filled(
                rect,
                egui::CornerRadius::same(theme::RADIUS_CONTROL),
                theme::BG_BOTTOM,
            );
            painter.rect_stroke(
                rect,
                egui::CornerRadius::same(theme::RADIUS_CONTROL),
                egui::Stroke::new(1.0, theme::BORDER),
                egui::StrokeKind::Inside,
            );
        }
    }
    ui.add_space(11.0);
}

/// 列表里每一条要怎么打扮。
///
/// 模组的脸压在 jar 里、资源包的脸是包里的 `pack.png`、存档是游戏截的那张
/// `icon.png`；光影包没有脸可画。名字的写法也不一样（资源包要按游戏里那样
/// 上色加粗，模组只写文件名）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Look {
    /// 模组：从 jar 里挖图标，名字就是文件名。
    Mod,
    /// 资源包：从包里取 `pack.png`，名字用 `pack.mcmeta` 里那句带颜色的话。
    Pack,
    /// 存档与备份：游戏存世界时截的 `icon.png`。
    Save,
    /// 光影包：包里没有图，游戏也不读图，这一栏就不画格子。
    Shader,
}

/// 列表这一批的打扮：怎么取图标、进场进度、按钮能不能点。
///
/// 三个参数单独摆出来会让 `item_list` 顶到 8 个形参（clippy 的上限是 7），
/// 而它们本来就是「这一批怎么画」的同一件事，收成一份更顺。
struct Rows {
    look: Look,
    reveal: Option<f32>,
    busy: bool,
}

/// 一个条目列表（模组 / 资源包 / 存档共用）。
/// 盘上的 jar → 它自己声明的身份（id + 英文名）。
///
/// 读一个 jar 要开文件、跳去尾部读中央目录、再把那一小段元数据解压出来。
/// 单个不慢，可一页挂着两百个模组、每次 `reload` 都重来一遍就会卡住界面。
/// 大小和修改时间都没变，就当它是同一份东西，直接拿上次的结果。
fn cached_identity(item: &Item) -> aicraft_core::modmeta::Identity {
    type Cache =
        std::collections::HashMap<PathBuf, (u64, Option<u64>, aicraft_core::modmeta::Identity)>;
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Cache>> = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(Cache::new()));
    if let Ok(map) = cache.lock()
        && let Some((bytes, modified, identity)) = map.get(&item.path)
        && (*bytes, *modified) == (item.bytes, item.modified)
    {
        return identity.clone();
    }
    // 读不出来（占位 jar、坏包）就退回文件名：至少还看得出是哪个模组。
    let identity = aicraft_core::modmeta::read(&item.path)
        .ok()
        .flatten()
        .unwrap_or_else(|| aicraft_core::modmeta::Identity::from_filename(&item.name));
    if let Ok(mut map) = cache.lock() {
        map.insert(
            item.path.clone(),
            (item.bytes, item.modified, identity.clone()),
        );
    }
    identity
}

impl State {
    /// 把等着后台认的模组一次性取走。
    ///
    /// 取走而不是抄一份：同一批不必问两遍。没取到东西的那些在后台跑完之前
    /// 不会回来，所以取走之后这一页就「在等」—— 等的这段时间气泡里那条
    /// 链接仍然按 id 猜（猜错的等识别回来就改对了）。
    pub fn take_slug_asks(&mut self) -> Vec<aicraft_core::modslug::Ask> {
        self.slug_asks.drain().map(|(_, ask)| ask).collect()
    }

    /// 后台认完之后，把开着的气泡改成它该有的样子。
    ///
    /// 只在气泡正开着的时候才改：没开的时候下次 `ModInfo::about` 本来就会问
    /// 一次最新答案，不必在这儿动手。
    ///
    /// 两种结果都要落地。认出来了换成真地址；**问过、Modrinth 上没有的要把
    /// 那条锁起来** —— 气泡是先开的、指纹是后算完的，那时按 id 猜出来的地址
    /// 还挂着，不改就等于让玩家点进一个 404。
    pub fn refresh_mod_links(&mut self) {
        let Some(info) = self.mod_info.as_mut() else {
            return;
        };
        let Some(item) = self
            .mods
            .iter()
            .find(|item| item.path == info.path)
            .cloned()
        else {
            return;
        };
        match resolved_project(&item) {
            Some(project) => info.links.modrinth = Some(project.page()),
            None if asked_before(&ask_of(&item)) => info.links.modrinth = None,
            // 还没问完：先维持原来那条猜的地址，别在玩家眼皮底下把键弄灰。
            None => {}
        }
    }

    /// 这一份模组在列表第一行该写什么名字。
    fn mod_name_of(&self, item: &Item) -> String {
        self.mod_titles
            .get(&item.path)
            .cloned()
            .unwrap_or_else(|| {
                aicraft_core::instance::mod_display_name(&item.name).to_string()
            })
    }
}

/// 列表第一行该写什么名字。
///
/// 百科收了、也有译名，就写「中文名（英文名）」；收是收了但标题本来就是
/// 英文、或者压根没收录，就只写它自己的英文名 —— 别硬拼一个空括号，
/// 那看起来像少了一段。表就是模组下载那边同一张，译名不会两处不一样。
fn mod_title(item: &Item) -> String {
    let identity = cached_identity(item);
    match aicraft_core::modzh::name_of(&identity) {
        Some(zh) => format!("{}（{}）", zh, identity.name),
        None => identity.name.clone(),
    }
}

/// 调试用：`AICRAFT_MANAGE_SCROLL=<像素>`，没设就返回 None（照常让人滚）。
fn debug_scroll_offset() -> Option<f32> {
    std::env::var("AICRAFT_MANAGE_SCROLL")
        .ok()
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|v| *v > 0.0)
}

fn item_list(
    ui: &mut egui::Ui,
    state: &mut State,
    items: &[Item],
    empty_hint: &str,
    icons: &mut crate::icons::Cache,
    rows: Rows,
) -> Option<Action> {
    let Rows { look, reveal, busy } = rows;
    let mut action = None;
    if items.is_empty() {
        // 空列表不画框：一句淡字居中说明就行，套卡片反而像有个空盒子悬在那儿。
        ui.vertical_centered(|ui| {
            ui.label(
                egui::RichText::new(empty_hint)
                    .size(11.5)
                    .color(theme::TEXT_WEAK),
            );
        });
        return None;
    }

    let dir = state.root.join(sub_dir_name(state.section));
    // 滚动条往右沿外面长，不压在卡片上（见 `theme::scroll_outside`）。
    theme::scroll_outside(ui);
    let mut area = egui::ScrollArea::vertical()
        .id_salt("manage-list")
        .max_height((ui.available_height() - 8.0).max(160.0));
    // 调试用：`AICRAFT_MANAGE_SCROLL=<像素>` 把列表钉在那个滚动位置上。
    // 截「视口上沿把卡片切成什么样」时不必真去滚鼠标 —— 静图上滚轮
    // 不好复现，位置一飘截图就对不上了。
    if let Some(offset) = debug_scroll_offset() {
        area = area.vertical_scroll_offset(offset);
    }
    let list_out = area
        .show(ui, |ui| {
            // 滚动区真正看得见的那一块。要点开某一行的气泡时，得先确认
            // 那张卡整张都在这块里面 —— 露出来的区域要跟卡片严丝合缝。
            let viewport = ui.clip_rect();
            // 这一行感叹号键的中心。点没点都要记：`AICRAFT_MOD_INFO`
            // 那条口子得知道气泡该从哪儿长出来。
            let mut info_at: Option<egui::Pos2> = None;
            for (index, item) in items.iter().enumerate() {
                theme::reveal_row(ui, index, reveal, |ui| {
                let card = theme::card().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        match look {
                            Look::Mod => {
                                // 键用整个路径（不只是文件名）：不同版本目录里
                                // 同名的模组是两件东西，共用一张脸会串。
                                let key = format!("mod:{}", item.path.display());
                                let ready = icons.want_jar(&key, &item.path);
                                icon_slot(ui, icons, &key, ready);
                            }
                            Look::Pack => {
                                let key = format!("pack:{}", item.path.display());
                                // 包里没带 pack.png 的（本机就有一个）：灰块跟「还在加载」
                                // 长得一模一样，会让人以为卡住了。这里只留白，让文字
                                // 仍然跟别的行对齐。
                                if icons.is_failed(&key) {
                                    ui.add_space(ICON_SLOT_WIDTH);
                                } else {
                                    let ready = icons.want_pack(&key, &item.path);
                                    icon_slot(ui, icons, &key, ready);
                                }
                            }
                            // 光影包这一栏不留格子：包里没有图，游戏那边也不读
                            // 缩略图，硬凑一张只会让人以为那是作者画的。
                            Look::Shader => {}
                            Look::Save => {
                                let key = format!("save:{}", item.path.display());
                                if icons.is_failed(&key) {
                                    ui.add_space(ICON_SLOT_WIDTH);
                                } else {
                                    let ready = icons.want_save(&key, &item.path);
                                    icon_slot(ui, icons, &key, ready);
                                }
                            }
                        }
                        let update = if look == Look::Mod {
                            state.pending_update(&item.path).cloned()
                        } else {
                            None
                        };
                        // 停用的模组名字里带着我们自己加的 `.disabled`：显示时摘掉，
                        // 不然玩家会以为文件名本来就这样。
                        let disabled =
                            look == Look::Mod && aicraft_core::instance::is_disabled(&item.path);
                        ui.vertical(|ui| {
                            let name_color = if disabled {
                                theme::TEXT_WEAK
                            } else {
                                theme::TEXT
                            };
                            if look == Look::Mod {
                                // 模组写两行。第一行是它自己认的名字：百科有译名
                                // 就写「中文名（英文名）」，没有就只写英文名。
                                let shown = state.mod_name_of(item);
                                ui.label(
                                    egui::RichText::new(shown)
                                        .size(12.5)
                                        .strong()
                                        .color(name_color),
                                );
                                // 第二行是盘上那个文件本身，连后缀一起写：停用的
                                // 那份名字里就带着 `.disabled`，比另起一行解释直接。
                                // 状态也并进这一行 —— 单独占一行会让这一张卡片比
                                // 上下都高出一截，列表看起来像卡了一下。
                                // 不写大小：这一行要摆的是「盘上是哪个文件」，
                                // 几 MB 对认人没有帮助，倒是会把名字挤去截断。
                                // 名字太长就截断：一行放不下时先牺牲它。
                                let detail = if disabled {
                                    format!("{} · 已停用", item.name)
                                } else {
                                    item.name.clone()
                                };
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(detail)
                                            .size(10.5)
                                            .color(theme::TEXT_FAINT),
                                    )
                                    .truncate(),
                                );
                            } else {
                                let shown = match look {
                                    Look::Pack => pack_label(&item.name),
                                    _ => item.name.clone(),
                                };
                                ui.label(
                                    egui::RichText::new(shown)
                                        .size(12.5)
                                        .strong()
                                        .color(name_color),
                                );
                            }
                            // 有新版本时再添一行「0.6.9 → 0.6.13」：玩家要知道
                            // 自己从哪儿升到哪儿，光一个「更新」不敢点。
                            if let Some(check) = &update {
                                ui.label(
                                    egui::RichText::new(format!(
                                        "{} → {}",
                                        check.current.as_deref().unwrap_or("当前版本"),
                                        check
                                            .latest
                                            .as_ref()
                                            .map(|l| l.version_number.as_str())
                                            .unwrap_or("最新版本")
                                    ))
                                    .size(10.5)
                                    .color(theme::accent_strong()),
                                );
                            } else if look != Look::Mod {
                                ui.label(
                                    egui::RichText::new(crate::human_size(item.bytes as f64))
                                        .size(10.5)
                                        .color(theme::TEXT_WEAK),
                                );
                            }
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            // 开关只画不翻，真状态等主界面改完磁盘、重扫过再回来：
                            // 否则改名失败时它会先跳过去、再跳回来，像在抽筋。
                            if look == Look::Mod {
                                const SWITCH_W: f32 = 40.0;
                                // 高度跟旁边的图标键取同一个常量：差一像素，
                                // 并排的两颗圆角方块就能看出错位。
                                let toggle = ui
                                    .allocate_ui(
                                        egui::vec2(SWITCH_W, theme::ROW_CONTROL_H),
                                        |ui| theme::switch(ui, "", !disabled, !busy),
                                    )
                                    .inner
                                    .on_hover_text(if disabled {
                                        "启用：重命名去除 .disabled 后缀，游戏下次启动时会加载"
                                    } else {
                                        "停用：重命名添加 .disabled 后缀，文件仍保留在 mods/ 目录中"
                                    });
                                if toggle.clicked() && !busy {
                                    action = Some(Action::ToggleMod {
                                        path: item.path.clone(),
                                        enabled: disabled,
                                    });
                                }
                            }
                            // 两个操作改成图标：一行里还要摆名字、开关和「更新」，
                            // 「打开」「删除」各占 60 上下，名字就被挤去截断了。
                            if theme::trash_button(ui, !busy).clicked() {
                                state.pending_delete = Some(item.path.clone());
                            }
                            if theme::folder_button(ui, !busy).clicked() {
                                action = Some(Action::OpenFolder(item.path.clone()));
                            }
                            // 感叹号键排在文件夹键左边：这一行先问「它是谁」，
                            // 再问「文件在哪」，最后才是「不要了」。
                            let info = theme::info_button(ui, !busy);
                            info_at = Some(info.rect.center());
                            if info.clicked() {
                                // 再点一次同一颗就收起来。
                                if state
                                    .mod_info
                                    .as_ref()
                                    .is_some_and(|open| open.path == item.path)
                                {
                                    state.mod_info = None;
                                    state.info_pending = None;
                                    state.info_rect = None;
                                    state.info_scrolled = false;
                                } else {
                                    // 交给下面那段：先把这张卡滚进视野，再开气泡。
                                    state.info_pending = Some(item.path.clone());
                                }
                            }

                            // 「更新」排在感叹号键左边：先告诉玩家有新版本，
                            // 再问「它是谁」。图标比一个「更新」字样窄一半，
                            // 这一行挤着开关、文件夹、删除、感叹号四颗键。
                            if update.is_some() && theme::update_button(ui, !busy).clicked() {
                                action = Some(Action::UpdateMod(item.path.clone()));
                            }
                        });
                    });
                    // 真点了一下当然要开；没点就是调试口子点名要的那一份。
                    // 进场动画还没演完就先不开：糊底抓的那张干净界面里，
                    // 半透明的卡片会把底下的壁纸透出来，露出来的那一块就脏了。
                    let asked = reveal.is_none()
                        && state
                            .info_ask
                            .as_deref()
                            .is_some_and(|want| item.name.contains(want));
                    if asked {
                        state.info_ask = None;
                        state.info_pending = Some(item.path.clone());
                    }
                });
                // 气泡要留清楚的是**整张卡片**，不是里面那一行：卡片有自己的
                // 圆角和内边距，只留内层矩形的话边上还糊着一圈，看着像没擦干净。
                //
                // 开之前还得让这张卡整张滚进视野：列表滚到一半时点开，卡片
                // 下半截正压在滚动区边上，露出来的就成了半张被切掉的卡。
                // 卡片的矩形得等它画完才拿得到，所以气泡在这儿才真开起来。
                if state.info_pending.as_deref() == Some(item.path.as_path()) {
                    let rect = card.response.rect;
                    // 卡片本身就比视野高的时候（窗口拖得很矮）怎么滚都露不全，
                    // 那就别等了 —— 等下去气泡永远开不出来，人只看见列表在跳。
                    let fits = rect.height() <= viewport.height();
                    let visible = fits && viewport.contains_rect(rect);
                    // 整张都已经在视野里就别动列表了：点一下就跳走，比被切的卡片更晃眼。
                    if !visible {
                        ui.scroll_to_rect(rect, Some(egui::Align::Center));
                        state.info_scrolled = true;
                    }
                    // 滚动是带缓动的：位置还在动的时候就开气泡，糊底那张定格
                    // 会停在中途的某一帧，露出来的清楚块就和列表里的卡片对不上了
                    // —— 看着像「滚过头了」。连着两帧位置一样才算落定。
                    let settled = state.info_rect == Some(rect);
                    state.info_rect = Some(rect);
                    let ready = !fits || (visible && (!state.info_scrolled || settled));
                    if ready {
                        state.info_pending = None;
                        state.info_rect = None;
                        state.info_scrolled = false;
                        let title = state.mod_name_of(item);
                        let at = info_at.unwrap_or(rect.center());
                        state.mod_info = Some(ModInfo::about(item, title, rect, at));
                    }
                }
                });
                ui.add_space(6.0);
            }
        });
    // 这一页原先连渐变都没垫：卡片滚到边上是被一刀平切的，补上渐变遮一下。
    theme::fade_scrolled(ui, &list_out);
    let _ = dir;
    action
}

/// 资源包的文件名里常被作者塞进 `§6`、`§l` 这类游戏格式码 —— 他是指望游戏
/// 渲染成彩色名字，可到了资源管理器和这里就是一串 `§r§0`。列表里把代码去掉，
/// 只留文字；去掉之后什么都不剩（比如名字只由格式码组成）就退回原名。
fn pack_label(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut chars = name.chars();
    while let Some(ch) = chars.next() {
        if ch == '§' {
            chars.next();
            continue;
        }
        out.push(ch);
    }
    // 代码两边常留着空格，剥掉之后就变成两个挨在一起，顺手压成一个。
    let mut squeezed = String::with_capacity(out.len());
    for ch in out.chars() {
        if ch == ' ' && squeezed.ends_with(' ') {
            continue;
        }
        squeezed.push(ch);
    }
    let trimmed = squeezed.trim();
    if trimmed.is_empty() {
        name.to_string()
    } else {
        trimmed.to_string()
    }
}

/// 概览分区：这一份实例长什么样——游戏版本、加载器、以及导出的入口。
///
/// 叫「概览」而不是「加载器」是因为它现在管的不止加载器：底座版本能换、
/// 加载器能换、整份实例还能导出。从整合包导入的实例会把前两项锁住
/// （见 `aicraft_core::instancecfg::InstanceConfig::from_pack`）。
fn loader_section(
    ui: &mut egui::Ui,
    state: &mut State,
    game_dir: &Path,
    busy: bool,
    reveal: Option<f32>,
) -> Option<Action> {
    let mut action = None;
    // 这一页的卡片按自己的出场次序排队，跟文件列表的行号是同一个意思。
    let mut index = 0usize;

    // 从整合包导入的实例：游戏版本与加载器种类都锁住。
    // 包里那一套组合是打包的人验过的，换掉之后模组大概率当场报错，
    // 与其让人换完再回来问「为什么崩了」，不如一开始就不给这个按钮。
    // 加载器版本仍然可以换（同一种加载器内的版本更替不影响包的兼容性）。
    let from_pack = state.game.from_pack;

    theme::reveal_row(ui, index, reveal, |ui| {
        theme::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!("Minecraft {}", state.mc_version))
                        .size(12.5)
                        .color(theme::TEXT),
                );
                // 加载器是谁：版本列表那一行只画了一枚形状，这儿补上名字。
                if let Some((kind, version)) = state.loader.clone() {
                    ui.add_space(6.0);
                    theme::chip_loader(ui, Some(kind), &format!("{} {}", kind.label(), version));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if from_pack {
                        theme::chip(ui, "整合包锁定");
                    } else if theme::small_ghost_button(ui, "更换", !busy, 58.0).clicked() {
                        state.change_game = Some(ChangeGameDraft::new(&state.mc_version));
                    }
                    ui.add_space(6.0);
                    // 版本列表那一行原来挂着「校验资源」，详情卡片撤掉之后
                    // 这个动作归到「概览」：它管的正是这一份实例整体完不完整。
                    if theme::small_ghost_button(ui, "校验资源", !busy, 76.0).clicked()
                    {
                        action = Some(Action::VerifyResources);
                    }
                });
            });
            ui.add_space(2.0);
            // 副标题给的是这一份实例的目录：玩家想加模组、找存档、改配置，
            // 最终都要落到这个路径上，写出来比「现在用 Fabric x.y」有用。
            // 加载器是谁，下面三张卡片已经说得更清楚了。
            let path_text = state.version_path.display().to_string();
            ui.add(
                egui::Label::new(
                    egui::RichText::new(&path_text)
                        .size(11.0)
                        .color(theme::TEXT_WEAK),
                )
                .truncate(),
            )
            .on_hover_text(path_text);
        });
    });
    index += 1;
    ui.add_space(10.0);

    // 只在真的缺底座时出现：清单里写着父版本，盘上却没有那个目录。
    // 这种实例现在一启动就只剩一句「系统找不到指定的路径」，
    // 压平之后它自己就是完整的，连底座都不用装。
    if let Some(parent) = state.missing_parent.clone() {
        let mut flatten = false;
        theme::reveal_row(ui, index, reveal, |ui| {
            theme::card().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                // 按钮就贴着标题放，不用右对齐：内容区一旦比窗口宽，
                // 右对齐会把按钮顶到可视范围之外（这一页的卡片本来就容易溢出）。
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("缺少前置版本：{}", parent))
                            .size(12.5)
                            .color(theme::WARN),
                    );
                    ui.add_space(10.0);
                    if ui
                        .add_enabled(!busy, egui::Button::new("压平"))
                        .clicked()
                    {
                        flatten = true;
                    }
                });
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(format!(
                            "清单声明它建立在 {} 之上，但 versions/{} 目录不存在，因此当前无法启动。",
                            parent, parent
                        ))
                        .size(10.5)
                        .color(theme::TEXT_WEAK),
                    )
                    .wrap(),
                );
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(format!(
                            "压平会将 {} 的内容合并进当前清单，之后无需安装它即可启动。",
                            parent
                        ))
                        .size(10.5)
                        .color(theme::TEXT_WEAK),
                    )
                    .wrap(),
                );
            });
        });
        index += 1;
        ui.add_space(10.0);
        if flatten {
            // 立刻交出去：下面的加载器列表还可能再发一次「取版本列表」，
            // 那个动作会把这个覆盖掉，压平就点了没反应。
            return Some(Action::Flatten);
        }
    }

    let installed = state.loader.clone();

    for kind in LoaderKind::ALL {
        let blocked = matches!(&installed, Some((k, _)) if *k != kind);
        // 整合包导入的实例：换到别家加载器会把包里那套组合打散，锁住。
        // 同一家内部的版本更替仍然放行——那是「换版本」，不是「换种类」。
        let locked = from_pack && blocked;
        let open = state.loader_open == Some(kind);
        let mut toggled = false;
        let mut chosen: Option<String> = None;

        theme::reveal_row(ui, index, reveal, |ui| {
            theme::card().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    // 图标排在名字前面：三家的名字头两个字母一模一样，
                    // 一列排下来光读字很难分，有个形状先落进眼睛里。
                    let (icon_rect, _) =
                        ui.allocate_exact_size(egui::Vec2::splat(16.0), egui::Sense::hover());
                    theme::loader_glyph(ui, icon_rect, Some(kind));
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(kind.label())
                            .size(13.5)
                            .strong()
                            .color(if blocked {
                                theme::TEXT_FAINT
                            } else {
                                theme::TEXT
                            }),
                    );
                    ui.add_space(8.0);
                    match &installed {
                        Some((k, version)) if *k == kind => {
                            theme::chip(ui, "已安装");
                            ui.label(
                                egui::RichText::new(version)
                                    .size(11.5)
                                    .color(theme::TEXT_WEAK),
                            );
                        }
                        Some((k, version)) => {
                            ui.label(
                                egui::RichText::new(if locked {
                                    // 锁住时换个说法：不是「换了会怎样」，而是「不给换」。
                                    format!("整合包已锁定 {}，仅可更换其版本", k.label())
                                } else {
                                    format!("安装此项将替换现有的 {} {}", k.label(), version)
                                })
                                .size(11.0)
                                .color(if locked { theme::TEXT_FAINT } else { theme::WARN }),
                            );
                        }
                        None => {
                            ui.label(
                                egui::RichText::new("可安装")
                                    .size(11.0)
                                    .color(theme::accent_strong()),
                            );
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let chevron = theme::chevron_button(ui, open, !busy && !locked);
                        // 锁定这件事不说清，玩家只会以为箭头坏了。
                        let chevron = if locked {
                            chevron.on_hover_text("此实例由整合包导入，加载器种类已锁定")
                        } else {
                            chevron
                        };
                        if chevron.clicked() {
                            toggled = true;
                        }
                    });
                });

                if !open {
                    return;
                }

                ui.add_space(8.0);
                if state.loader_loading {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            egui::RichText::new(format!("正在获取 {} 的版本列表…", kind.label()))
                                .size(11.0)
                                .color(theme::TEXT_WEAK),
                        );
                    });
                    return;
                }
                if let Some(err) = &state.loader_error {
                    ui.label(
                        egui::RichText::new(format!("未能获取版本列表：{}", err))
                            .size(11.0)
                            .color(theme::DANGER),
                    );
                    return;
                }
                if state.loader_versions.is_empty() {
                    return;
                }
                let current = installed
                    .as_ref()
                    .filter(|(k, _)| *k == kind)
                    .map(|(_, version)| version.clone());
                let versions = state.loader_versions.clone();
                egui::ScrollArea::vertical()
                    .id_salt("manage-loader-list")
                    .max_height(168.0)
                    .show(ui, |ui| {
                        for lv in versions {
                            let is_current = current.as_deref() == Some(lv.version.as_str());
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new(&lv.version).size(12.0).color(
                                    if is_current {
                                        theme::accent_strong()
                                    } else {
                                        theme::TEXT
                                    },
                                ));
                                if is_current {
                                    theme::chip(ui, "当前");
                                } else if !lv.stable {
                                    theme::chip(ui, "预览版");
                                }
                                if is_current {
                                    return;
                                }
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        // 已经有一个加载器时（不管是同一家换版本，还是换另一家），
                                        // 这一行的动作都是「切换」；纯原版装第一个才叫「安装」。
                                        let label = if current.is_some() || blocked {
                                            "切换"
                                        } else {
                                            "安装"
                                        };
                                        if ui.add_enabled(!busy, egui::Button::new(label)).clicked() {
                                            chosen = Some(lv.version.clone());
                                        }
                                    },
                                );
                            });
                            ui.add_space(4.0);
                        }
                    });
            });
        });
        index += 1;

        if toggled {
            if open {
                state.loader_open = None;
            } else {
                state.loader_open = Some(kind);
                state.loader_versions.clear();
                state.loader_error = None;
                state.loader_for = None;
            }
        }

        if let Some(version) = chosen {
            return Some(Action::SwitchLoader { kind, version });
        }

        if state.loader_open == Some(kind)
            && !state.loader_loading
            && state.loader_error.is_none()
            && !state.loader_is_fresh(kind)
        {
            state.loader_loading = true;
            action = Some(Action::LoadLoaderVersions(kind));
        }

        ui.add_space(8.0);
    }

    // 「整份实例」的动作收在一张卡里：升级、导出、删除，动辄影响整个目录，
    // 和上面那几个「装哪个加载器」不是一类事。以前它们散在三处（升级按钮在
    // 版本行、导出和删除各占一张卡），一页看下来像三张不同的页面拼起来的。
    theme::reveal_row(ui, index, reveal, |ui| {
        theme::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("当前实例")
                        .size(12.5)
                        .color(theme::TEXT),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    // 删除排最右、还隔着一颗「导出整合包」：别让它紧贴着主按钮，
                    // 手指从「版本升级」上滑一下不该落到唯一不可逆的那一颗上。
                    if theme::small_danger_button(ui, "删除实例", !busy, 76.0).clicked()
                    {
                        action = Some(Action::DeleteInstance);
                    }
                    ui.add_space(6.0);
                    let can_export = !busy && state.exporting.is_none();
                    if theme::small_ghost_button(ui, "导出整合包", can_export, 88.0).clicked()
                    {
                        let rows =
                            aicraft_core::packexport::catalog(&state.version_path, &state.version);
                        state.export = Some(ExportDraft::new(&state.version, rows));
                        state.export_notice = None;
                    }
                    ui.add_space(6.0);
                    // 版本升级：不是把这一份就地改上去，而是复制成一份挂在更高
                    // 版本上的新实例。原地升不可逆，出事只能重装，所以按钮上写的
                    // 是「升级」，做出来的是一份新的。
                    let can_upgrade = !busy && !from_pack;
                    if theme::small_primary_button(ui, "版本升级", can_upgrade, 88.0).clicked()
                    {
                        state.upgrade = Some(upgrade_draft_for(state, game_dir));
                    }
                });
            });
            if let Some(text) = &state.exporting {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        egui::RichText::new(text)
                            .size(11.0)
                            .color(theme::accent_strong()),
                    );
                });
            } else if let Some((text, ok)) = &state.export_notice {
                ui.add_space(4.0);
                ui.label(egui::RichText::new(text).size(11.0).color(if *ok {
                    theme::accent_strong()
                } else {
                    theme::DANGER
                }));
            }
        });
    });
    index += 1;
    ui.add_space(8.0);

    // 只在纯原版时留一句说明：装好加载器之后，那几行状态（「已安装」/「会替掉 …」）
    // 已经把该说的都说完了，底下再挂一段小字只会让这一页更啰嗦。
    if action.is_none() && installed.is_none() {
        ui.add_space(2.0);
        theme::reveal_row(ui, index, reveal, |ui| {
            ui.label(
                egui::RichText::new(
                    "这些加载器均基于同一个原版版本：安装后启动参数会自动包含它们。",
                )
                .size(10.5)
                .color(theme::TEXT_FAINT),
            );
        });
    }

    action
}

/// 「游戏设置」那一栏：这一份实例自己的 Java、内存与 JVM 参数。
///
/// 默认整块沿用全局设置——绝大多数人不会有第二个想法，把三个控件直接摊在
/// 这里只会让人以为「每个版本都得单独调」。取消勾选之后才长出下面这一套，
/// 而且改完要按「保存」才落盘：这些值会直接进下一次启动的命令行，边拖边存
/// 反而容易出现「拖到一半关掉，留下一个半截的数字」。
fn game_section(
    ui: &mut egui::Ui,
    state: &mut State,
    game_dir: &Path,
    settings: &aicraft_core::settings::Settings,
    java: &mut crate::settings::JavaScan,
    busy: bool,
    reveal: Option<f32>,
) -> Option<Action> {
    let mut action = None;
    // 这一栏的出场次序：先勾选框那一行，再是下面的设置卡片。
    let mut index = 0usize;
    // 「自动选择」挑谁，取决于这一份版本的清单，两张卡都要用同一个结论。
    let instance = state.version.clone();
    java.start();
    let runtimes = java.runtimes();
    let auto = auto_java(game_dir, &instance, runtimes);
    let game = &mut state.game;
    let was_following = game.follow_global;

    // 勾选框这一行永远在：取消勾选之后要能勾回去。
    let mut toggled = false;
    theme::reveal_row(ui, index, reveal, |ui| {
        ui.horizontal(|ui| {
            let response = ui.add_enabled(
                !busy,
                egui::Checkbox::new(&mut game.follow_global, "沿用全局设置"),
            );
            toggled = theme::hand(response).changed();
            ui.label(
                egui::RichText::new("取消勾选后，此实例使用独立的内存、窗口、Java 与 JVM 参数")
                    .size(10.5)
                    .color(theme::TEXT_WEAK),
            );
        });
    });
    index += 1;
    // 勾回去是「不再用自己那一套」这个决定本身，不用再点一次保存：
    // 不落盘的话下次启动还会捡起旧的那份设置，勾选框就成了摆设。
    if toggled && game.follow_global {
        action = Some(Action::SaveGameConfig(Box::new(game.clone())));
    }

    if game.follow_global {
        ui.add_space(10.0);
        theme::reveal_row(ui, index, reveal, |ui| {
            theme::card().show(ui, |ui| {
                ui.set_width((ui.available_width() - 32.0 - 24.0).max(320.0));
                label_row(ui, "内存", &format!("{} MiB", settings.memory_mb()));
                let java_value = match &settings.java_path {
                    Some(path) => crate::settings::describe_java(path, runtimes),
                    // 自动也有确定的答案：这一份版本实际会用哪个 Java。
                    None => auto.text.clone(),
                };
                label_row(
                    ui,
                    "游戏窗口大小",
                    &crate::window_choice::text(
                        settings.window_mode,
                        settings.window_width,
                        settings.window_height,
                    ),
                );
                label_row(ui, "Java", &java_value);
                label_row(ui, "JVM 参数", &jvm_preview(&settings.jvm_args));
                label_row(
                    ui,
                    "自动优化 JVM 参数",
                    if settings.tune_jvm { "开启" } else { "关闭" },
                );
            });
        });
        // 注意别直接 return None：刚勾回「沿用全局」时那一次保存就挂在这里。
        return action;
    }

    // 刚在这一次点击里从「沿用全局」切过来时，下面那几个值还是这份文件里的
    // 旧默认（4096 / 自动 / 空），跟玩家刚才在全局页看到的对不上，先对齐一次。
    // 只在**这一次点击**里抄：文件里本来就存着一套的，按它自己的来。
    if was_following && !game.follow_global {
        seed_from_global(game, settings);
    }

    ui.add_space(10.0);
    theme::reveal_row(ui, index, reveal, |ui| {
        theme::card().show(ui, |ui| {
            ui.set_width((ui.available_width() - 32.0 - 24.0).max(320.0));

            // ---- 内存 ----
            ui.label(
                egui::RichText::new("内存")
                    .size(12.0)
                    .color(theme::TEXT_WEAK),
            );
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if theme::radio(ui, game.auto_memory, "自动分配内存").clicked() {
                    game.auto_memory = true;
                }
                ui.add_space(18.0);
                if theme::radio(ui, !game.auto_memory, "手动选择内存").clicked() {
                    if game.auto_memory
                        && let Some(memory) = aicraft_core::meminfo::cached() {
                        game.max_memory_mb = aicraft_core::meminfo::recommended_mb(memory.total_mb);
                    }
                    game.auto_memory = false;
                }
            });
            ui.add_space(8.0);
            let manual = !game.auto_memory;
            let shown_mb = game.memory_mb();
            ui.horizontal(|ui| {
                const BOX_W: f32 = 74.0;
                let slider_w = (ui.available_width() - BOX_W - 46.0).max(80.0);
                let ceil = aicraft_core::meminfo::cached()
                    .map(|m| crate::settings::slider_ceiling(m.total_mb))
                    .unwrap_or(crate::settings::MEMORY_CEIL_MB);
                let mut ratio = (shown_mb.saturating_sub(crate::settings::MEMORY_FLOOR_MB) as f32
                    / (ceil - crate::settings::MEMORY_FLOOR_MB) as f32)
                    .clamp(0.0, 1.0);
                let drag = ui
                    .allocate_ui_with_layout(
                        egui::vec2(slider_w, 24.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| theme::slider(ui, &mut ratio, manual),
                    )
                    .inner;
                if drag.changed() && manual {
                    game.max_memory_mb = crate::settings::snap_mb(
                        crate::settings::MEMORY_FLOOR_MB
                            + (ratio * (ceil - crate::settings::MEMORY_FLOOR_MB) as f32) as u32,
                    );
                }
                ui.add_space(8.0);
                let mut typed = shown_mb;
                let box_resp = ui.add_enabled(
                    manual,
                    egui::DragValue::new(&mut typed)
                        .range(
                            crate::settings::MEMORY_FLOOR_MB..=crate::settings::MEMORY_CEIL_MB,
                        )
                        .speed(64.0)
                        .suffix(""),
                );
                if box_resp.changed() {
                    game.max_memory_mb = crate::settings::snap_mb(typed);
                }
                ui.label(egui::RichText::new("MiB").size(11.5).color(theme::TEXT_WEAK));
            });
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(if game.auto_memory {
                    format!("按本机内存自动分配，当前为 {} MiB。", game.memory_mb())
                } else {
                    format!(
                        "手动指定 {} MiB，将作为 -Xmx 传给此实例。",
                        game.max_memory_mb
                    )
                })
                .size(10.5)
                .color(theme::TEXT_WEAK),
            );

            crate::settings::divider(ui);

            // ---- 游戏窗口大小 ----
            // 与全局设置页共用 `window_choice`：预设表、反查、数字框都只有一份。
            ui.label(
                egui::RichText::new("游戏窗口大小")
                    .size(12.0)
                    .color(theme::TEXT_WEAK),
            );
            ui.add_space(4.0);
            // 与下面两个数字框同一条规矩：保存中整组不可点，免得半路改出一套
            // 没写进磁盘的尺寸。
            ui.add_enabled_ui(!busy, |ui| {
                crate::window_choice::combo(
                    ui,
                    "manage-window-size",
                    &mut game.window_mode,
                    &mut game.window_width,
                    &mut game.window_height,
                );
            });
            if game.window_mode == aicraft_core::WindowMode::Fixed {
                ui.add_space(6.0);
                crate::window_choice::size_inputs(
                    ui,
                    &mut game.window_width,
                    &mut game.window_height,
                    !busy,
                );
            } else if let Some(hint) = crate::window_choice::hint(game.window_mode) {
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(hint)
                        .size(10.5)
                        .color(theme::TEXT_WEAK),
                );
            }

            crate::settings::divider(ui);

            // ---- Java ----
            ui.label(
                egui::RichText::new("Java")
                    .size(12.0)
                    .color(theme::TEXT_WEAK),
            );
            ui.add_space(4.0);
            let current_text = match &game.java_path {
                None => auto.text.clone(),
                Some(path) => crate::settings::describe_java(path, runtimes),
            };
            let combo = theme::combo(
                ui,
                "manage-java-choice",
                egui::RichText::new(current_text).size(12.0),
                ui.available_width(),
                |ui| {
                    ui.selectable_value(&mut game.java_path, None, "自动选择");
                    match runtimes {
                        None => {
                            ui.label(
                                egui::RichText::new("正在扫描本机的 Java…")
                                    .size(11.0)
                                    .color(theme::TEXT_WEAK),
                            );
                        }
                        Some([]) => {
                            ui.label(
                                egui::RichText::new("未扫描到本机的 Java；请在设置页「添加 Java 路径」中选择")
                                    .size(11.0)
                                    .color(theme::TEXT_WEAK),
                            );
                        }
                        Some(list) => {
                            for rt in list {
                                let label =
                                    format!("Java {} · {}", rt.major_version, rt.home().display());
                                ui.selectable_value(&mut game.java_path, Some(rt.path.clone()), label);
                            }
                        }
                    }
                },
            );
            theme::hand(combo);

            crate::settings::divider(ui);

            // ---- JVM 参数 ----
            ui.label(
                egui::RichText::new("JVM 参数")
                    .size(12.0)
                    .color(theme::TEXT_WEAK),
            );
            ui.add_space(4.0);
            // 调优开关和手写参数是两件事：前者由启动器按 Java 版本补，
            // 后者是玩家自己钉死的。开关放在输入框上面，先说清楚要不要。
            ui.horizontal(|ui| {
                // `theme::switch` 会占满 `available_width()`，在 horizontal 里不先
                // 收窄的话，右边那行中文会被挤出可视区。宽度与 mod 列表那颗开关
                // 取同一个值（`manage.rs` 里 `SWITCH_W`），两处开关一样宽。
                // 第二个参数是画在轨道左侧的可见标签，不是控件 id —— 这里传空串，
                // 中文写在开关右边，与同页其它行「先开关、后说明」的顺序一致。
                const SWITCH_W: f32 = 40.0;
                let toggle = ui
                    .allocate_ui(
                        egui::vec2(SWITCH_W, theme::ROW_CONTROL_H),
                        |ui| theme::switch(ui, "", game.tune_jvm, !busy),
                    )
                    .inner;
                if toggle.clicked() && !busy {
                    game.tune_jvm = !game.tune_jvm;
                }
                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new("自动优化 JVM 参数")
                        .size(12.0)
                        .color(theme::TEXT_WEAK),
                );
            });
            ui.add_space(2.0);
            ui.label(
                egui::RichText::new(if game.tune_jvm {
                    "按此实例实际选中的 Java 版本补一套 GC 调优参数；手写参数排在后面，可以覆盖其中任意一项。"
                } else {
                    "关闭后只传 -Xmx，不再补任何 GC 调优参数。"
                })
                .size(10.5)
                .color(theme::TEXT_WEAK),
            );
            ui.add_space(6.0);
            let mut resp = ui.add(
                egui::TextEdit::multiline(&mut game.jvm_args)
                    .hint_text("-XX:+UseG1GC")
                    .desired_rows(2)
                    .desired_width(f32::INFINITY),
            );
            theme::input_menu(&mut resp, &mut game.jvm_args, false);

            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if theme::primary_button(ui, "保存", !busy).clicked() {
                    action = Some(Action::SaveGameConfig(Box::new(game.clone())));
                }
                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new("仅影响此实例，下次启动时生效。")
                        .size(10.5)
                        .color(theme::TEXT_WEAK),
                );
            });
        });
    });

    // 卡片贴着滚动区底边时，「保存」那行会被切掉半截——留一点余量，
    // 滚到底能看见整颗按钮。
    ui.add_space(10.0);
    let _ = game_dir;
    action
}

/// 「跟着全局走」那张卡里最多显示几行 JVM 参数。
///
/// 参数是玩家自己填的，数量没有上限；不封顶的话，一串 `-Dkey=value`
/// 会把这张卡撑得比整页还高，下面那句「想单独调这一份」就看不见了。
const JVM_PREVIEW_LINES: usize = 8;

/// 把一串 JVM 参数摊成一行一个。
///
/// 不摊的话交给自动换行，它会在连字符（`-Dminecraft.` 里的那个）上断行，
/// 一个参数被切成两半，读起来像是两个参数。超过上限的部分收成一句提示，
/// 具体内容进「关掉沿用全局」那张卡里的输入框看。
fn jvm_preview(args: &str) -> String {
    let items: Vec<&str> = args.split_whitespace().collect();
    if items.is_empty() {
        return "（没有额外参数）".to_string();
    }
    let mut text = items
        .iter()
        .take(JVM_PREVIEW_LINES)
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    if items.len() > JVM_PREVIEW_LINES {
        text.push_str(&format!(
            "\n……另有 {} 个参数",
            items.len() - JVM_PREVIEW_LINES
        ));
    }
    text
}

/// 「跟着全局走」那张卡里的只读一行：左边项目名，右边值。
///
/// 值自己换行、左边也永远留出 label 那一列的宽度——JVM 参数那种一长串
/// `-Dkey=value` 原来是用 painter 直接画的，一路画到卡片外面被裁掉，
/// 玩家只能看到前面几个参数。
fn label_row(ui: &mut egui::Ui, name: &str, value: &str) {
    const NAME_W: f32 = 72.0;
    let total = ui.available_width();
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(
            egui::vec2(NAME_W, 0.0),
            egui::Layout::left_to_right(egui::Align::Min),
            |ui| {
                ui.label(
                    egui::RichText::new(name)
                        .size(11.5)
                        .color(theme::TEXT_WEAK),
                );
            },
        );
        let rest = (total - NAME_W).max(60.0);
        ui.allocate_ui_with_layout(
            egui::vec2(rest, 0.0),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.set_max_width(rest);
                // 一行一句、放不下就结尾省略。交给自动换行的话，它会在
                // `-Dminecraft.` 那个连字符上断开，一个参数被切成两段，
                // 看着像两个参数。省略掉的部分在「关掉沿用全局」的输入框里。
                for line in value.split('\n') {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(line).size(11.5).color(theme::TEXT),
                        )
                        .truncate(),
                    );
                }
            },
        );
    });
    ui.add_space(2.0);
}

/// 第一次关掉「沿用全局」时，把全局那几个值抄进来当起点。
///
/// 不抄的话，玩家会看到内存从「自动 4.0 GiB」变成一个没见过的 4096，
/// 还得先猜「这是哪儿来的」。
fn seed_from_global(
    game: &mut aicraft_core::instancecfg::InstanceConfig,
    settings: &aicraft_core::settings::Settings,
) {
    game.auto_memory = settings.auto_memory;
    game.max_memory_mb = if settings.auto_memory {
        settings.memory_mb()
    } else {
        settings.max_memory_mb
    };
    game.jvm_args = settings.jvm_args.clone();
    game.java_path = settings.java_path.clone();
    game.tune_jvm = settings.tune_jvm;
    game.window_mode = settings.window_mode;
    game.window_width = settings.window_width;
    game.window_height = settings.window_height;
}

/// 导出对话框里的勾选表：这个实例里有什么，哪些要带走。
///
/// 只列顶层。玩家真正要决定的是「带不带存档、带不带日志」，而这一层
/// 正好就是这些决定的粒度；再往下铺开几百个模组文件，勾选会变成体力活。
///
/// 默认勾上模组、配置、资源包、光影包和 options.txt —— 别人装上就该
/// 和导出者看到的一样。存档、日志、截图属于导出者自己，列出来但不勾。
fn export_picker(ui: &mut egui::Ui, draft: &mut ExportDraft) {
    let (files, bytes) = draft.picked();
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new("选择要导出的内容")
                .size(11.5)
                .color(theme::TEXT_WEAK),
        );
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(format!("{} 个文件，{}", files, crate::human_size(bytes as f64)))
                .size(10.5)
                .color(theme::TEXT_FAINT),
        );
    });
    ui.add_space(3.0);

    if draft.rows.is_empty() {
        ui.label(
            egui::RichText::new("此实例目录中没有可导出的内容。")
                .size(11.0)
                .color(theme::WARN),
        );
        return;
    }

    // 勾选框本身还是 egui 那个：这里的行太多，自己画一个既没必要，
    // 也会和下面「文件数 / 大小」那两列对不齐。
    let mut changes: Vec<String> = Vec::new();
    egui::ScrollArea::vertical()
        .id_salt("manage-export-picker")
        .max_height(132.0)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            egui::Frame::NONE
                .fill(theme::BG_BOTTOM)
                .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
                .inner_margin(egui::Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    for row in &draft.rows {
                        let mut on = draft.is_ticked(&row.name);
                        ui.horizontal(|ui| {
                            if theme::hand(ui.checkbox(&mut on, "")).changed() {
                                changes.push(row.name.clone());
                            }
                            ui.add_space(2.0);
                            // 目录后面带一个斜杠，一眼看得出是文件夹还是单个文件。
                            let label = if row.is_dir {
                                format!("{}/", row.name)
                            } else {
                                row.name.clone()
                            };
                            ui.label(egui::RichText::new(label).size(12.0).color(theme::TEXT));
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.label(
                                        egui::RichText::new(crate::human_size(row.bytes as f64))
                                            .size(10.5)
                                            .color(theme::TEXT_FAINT),
                                    );
                                    ui.add_space(8.0);
                                    ui.label(
                                        egui::RichText::new(format!("{} 个文件", row.files))
                                            .size(10.5)
                                            .color(theme::TEXT_FAINT),
                                    );
                                },
                            );
                        });
                    }
                });
        });

    for name in changes {
        draft.toggle(&name);
    }

    if draft.ticked.is_empty() {
        ui.add_space(3.0);
        ui.label(
            egui::RichText::new("请至少选择一项：空整合包安装后不含任何内容。")
                .size(11.0)
                .color(theme::WARN),
        );
    }
}

/// 导出整合包的对话框：选格式、填名字和版本。
fn export_dialog(ctx: &egui::Context, state: &mut State, busy: bool) -> Option<Action> {
    let mut draft = state.export.take()?;
    let mut dismissed = false;
    let mut confirmed = None;

    let response = egui::Modal::new(egui::Id::unique("aicraft-manage-export"))
        .frame(theme::dialog_frame())
        .show(ctx, |ui| {
            ui.set_width(430.0);
            ui.label(
                egui::RichText::new("导出整合包")
                    .size(16.0)
                    .strong()
                    .color(theme::TEXT),
            );
            ui.add_space(2.0);
            ui.label(
                egui::RichText::new(format!("从实例 {} 导出整合包", state.version))
                    .size(11.5)
                    .color(theme::TEXT_WEAK),
            );
            ui.add_space(12.0);

            ui.label(
                egui::RichText::new("格式")
                    .size(11.5)
                    .color(theme::TEXT_WEAK),
            );
            ui.add_space(2.0);
            for format in ExportFormat::ALL {
                ui.horizontal(|ui| {
                    if theme::radio(ui, draft.format == format, format.label()).clicked() {
                        draft.format = format;
                    }
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(format.hint())
                            .size(10.5)
                            .color(theme::TEXT_FAINT),
                    );
                });
                ui.add_space(2.0);
            }
            ui.add_space(10.0);

            ui.label(
                egui::RichText::new("名称")
                    .size(11.5)
                    .color(theme::TEXT_WEAK),
            );
            let mut resp = ui.add(
                egui::TextEdit::singleline(&mut draft.name)
                    .hint_text("例如：我的整合包")
                    .desired_width(f32::INFINITY),
            );
            theme::input_menu(&mut resp, &mut draft.name, false);
            ui.add_space(8.0);

            ui.label(
                egui::RichText::new("版本")
                    .size(11.5)
                    .color(theme::TEXT_WEAK),
            );
            let mut resp = ui.add(
                egui::TextEdit::singleline(&mut draft.version)
                    .hint_text("例如：1.0.0")
                    .desired_width(f32::INFINITY),
            );
            theme::input_menu(&mut resp, &mut draft.version, false);
            ui.add_space(8.0);

            export_picker(ui, &mut draft);
            ui.add_space(8.0);

            if draft.name.trim().is_empty() {
                ui.label(
                    egui::RichText::new("名称不能为空，安装者需据此识别整合包。")
                        .size(11.0)
                        .color(theme::WARN),
                );
            } else {
                ui.label(
                    egui::RichText::new(format!(
                        "将保存为 .{}，格式为 {}",
                        draft.format.extension(),
                        draft.format.label()
                    ))
                    .size(11.0)
                    .color(theme::TEXT_WEAK),
                );
            }
            ui.add_space(14.0);

            let can_go = draft.can_export() && !busy;
            ui.horizontal(|ui| {
                if theme::dialog_button(ui, "取消", !busy, 92.0).clicked() {
                    dismissed = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::dialog_primary_button(ui, "选择位置并导出", can_go, 140.0).clicked() {
                        confirmed = Some(());
                    }
                });
            });
        });

    if response.should_close() {
        dismissed = true;
    }
    if let Some(()) = confirmed {
        Some(Action::ExportPack {
            format: draft.format,
            name: draft.name.trim().to_string(),
            version: draft.version.trim().to_string(),
            include: draft.ticked.clone(),
        })
    } else {
        if !dismissed {
            state.export = Some(draft);
        }
        None
    }
}

/// 更改游戏版本的确认框。
///
/// 换底座不是「改一个数字」：加载器要跟着重装一遍，而模组是按游戏版本挑的，
/// 换过去之后它们未必还认得新底座。这一页的东西（存档、配置、模组文件）
/// 一个都不会动，所以这里要讲清楚的是「动的是什么、可能坏的是什么」。
fn change_game_dialog(
    ctx: &egui::Context,
    state: &mut State,
    official: &[crate::versions::Entry],
    listing: bool,
    busy: bool,
) -> Option<Action> {
    let mut draft = state.change_game.take()?;
    let mut dismissed = false;
    let mut confirmed = false;

    let response = egui::Modal::new(egui::Id::unique("aicraft-manage-change-game"))
        .frame(theme::dialog_frame())
        .show(ctx, |ui| {
            ui.set_width(430.0);
            ui.label(
                egui::RichText::new("更改游戏版本")
                    .size(16.0)
                    .strong()
                    .color(theme::TEXT),
            );
            ui.add_space(2.0);
            ui.label(
                egui::RichText::new(format!(
                    "{} 当前基于 Minecraft {}",
                    state.version, state.mc_version
                ))
                .size(11.5)
                .color(theme::TEXT_WEAK),
            );
            ui.add_space(12.0);

            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("更换为")
                        .size(11.5)
                        .color(theme::TEXT_WEAK),
                );
                ui.add_space(8.0);
                let mut resp = ui.add(
                    egui::TextEdit::singleline(&mut draft.query)
                        .hint_text("搜索版本，例如 1.20")
                        .desired_width(180.0),
                );
                theme::input_menu(&mut resp, &mut draft.query, false);
            });
            ui.add_space(4.0);
            if official.is_empty() {
                if listing {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.add_space(2.0);
                        ui.label(
                            egui::RichText::new("正在获取官方版本清单…")
                                .size(11.5)
                                .color(theme::TEXT_WEAK),
                        );
                    });
                    ui.ctx().request_repaint();
                } else {
                    ui.label(
                        egui::RichText::new("尚未获取官方版本清单，请稍后重试。")
                            .size(11.0)
                            .color(theme::WARN),
                    );
                }
            } else {
                // 只列正式版：换底座是「把这一份搬到另一版上」，玩家要的是
                // 一个能好好玩下去的版本，快照和远古版本摆在这里只会碍事。
                let shown: Vec<&crate::versions::Entry> = official
                    .iter()
                    .filter(|e| e.kind == "release" && draft.matches(&e.id))
                    .collect();
                if shown.is_empty() {
                    ui.label(
                        egui::RichText::new("没有匹配的正式版。")
                            .size(11.0)
                            .color(theme::TEXT_FAINT),
                    );
                }
                egui::ScrollArea::vertical()
                    .id_salt("manage-change-game-list")
                    .max_height(190.0)
                    .show(ui, |ui| {
                        for entry in shown {
                            let current = entry.id == state.mc_version;
                            ui.horizontal(|ui| {
                                // 现在这一版也列出来、也标出来：让它消失反而会
                                // 让人以为「是不是没装」，标一句「当前」最省事。
                                if theme::radio(ui, draft.target == entry.id, &entry.id).clicked() {
                                    draft.target = entry.id.clone();
                                }
                                if current {
                                    theme::chip(ui, "当前");
                                }
                            });
                            ui.add_space(2.0);
                        }
                    });
            }
            ui.add_space(10.0);

            // 危害提示：这是这个弹窗存在的理由，写得具体一点。
            theme::card().show(ui, |ui| {
                ui.set_width((ui.available_width() - 32.0).max(320.0));
                for line in [
                    "更换版本会把实例重新挂到新的游戏版本上，加载器需随之重新安装。",
                    "存档、配置与模组文件均不会被删除。",
                    "但模组是按游戏版本选择的：它们在新版本上可能无法运行，甚至启动即崩溃。",
                    "如需回退，重新选择原来的版本即可。",
                ] {
                    ui.label(
                        egui::RichText::new(line)
                            .size(10.5)
                            .color(theme::TEXT_WEAK),
                    );
                }
            });
            ui.add_space(8.0);

            if !draft.changed(&state.mc_version) && !official.is_empty() {
                ui.label(
                    egui::RichText::new("请选择一个与当前不同的版本。")
                        .size(11.0)
                        .color(theme::TEXT_FAINT),
                );
            }
            ui.add_space(12.0);

            let can_go = draft.changed(&state.mc_version) && !busy;
            ui.horizontal(|ui| {
                if theme::dialog_button(ui, "取消", !busy, 92.0).clicked() {
                    dismissed = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::dialog_primary_button(ui, "更换并重装加载器", can_go, 170.0)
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
        Some(Action::ChangeGameVersion(draft.target.trim().to_string()))
    } else {
        if !dismissed {
            state.change_game = Some(draft);
        }
        None
    }
}

/// 给升级对话框起一张草稿：候选清单现在就去盘上点一遍。
///
/// 只读盘，不问网络 —— 打开对话框不该等一个请求。加载器版本那一栏等玩家
/// 真的选了版本和种类，再交给主界面去拉。
fn upgrade_draft_for(state: &State, game_dir: &Path) -> UpgradeDraft {
    let mut draft = UpgradeDraft::new();
    draft.kind = state.loader.as_ref().map(|(kind, _)| *kind);
    draft.base_kind = draft.kind;
    // 本来就是纯原版的实例，开关一进来就是开着的 —— 它确实没有加载器可装，
    // 摆一个「加载器」下拉在那儿让人挑反而像是默认要给他装一个。
    draft.vanilla = draft.kind.is_none();
    draft.load_rows(aicraft_core::upgrade::candidates(game_dir, &state.version));
    draft
}

/// 版本升级的对话框：选版本、选加载器、挑要带走的东西。
fn upgrade_dialog(
    ctx: &egui::Context,
    state: &mut State,
    official: &[crate::versions::Entry],
    listing: bool,
    busy: bool,
) -> Option<Action> {
    let mut draft = state.upgrade.take()?;
    let current = state.mc_version.clone();
    let mut dismissed = false;
    let mut confirmed = false;
    let mut action = None;

    // 糊底：和启动那张同一个做法 —— 先抓一张干净的界面，下一帧磨糊了铺上去。
    // 抓图没回来之前什么都不画，宁可慢半帧，也不要把弹窗自己磨进去。
    draft.veil.request(ctx);
    if !draft.veil.ready() {
        state.upgrade = Some(draft);
        return action;
    }
    let animate = theme::animations_on();
    // 弹出：卡片从中间长开，糊底跟着一起浮上来。
    let pop = theme::pop_in(&mut draft.pop_at, animate, ctx);
    let (scale, veil_alpha) = match pop {
        Some(pop) => (pop.scale, pop.veil),
        None => (1.0, 1.0),
    };
    // 翻页：新的一页从边上滑进来。
    let slide = theme::step_slide(&mut draft.slide, draft.step, animate, ctx);
    let (slide_dx, slide_alpha) = match slide {
        Some((progress, forward)) => {
            let enter = theme::step_enter(progress, forward);
            (enter.dx, enter.alpha)
        }
        None => (0.0, 1.0),
    };
    draft.veil.paint_with(ctx, veil_alpha);

    let response = egui::Modal::new(egui::Id::unique("aicraft-manage-upgrade"))
        // 底已经自己铺好了，这里不要再压一层黑。
        .backdrop_color(egui::Color32::TRANSPARENT)
        .frame(theme::dialog_frame())
        .show(ctx, |ui| {
            ui.set_width(470.0);
            let last = draft.step + 1 >= UPGRADE_STEPS;

            // 抬头。标题用主题色放在正中；左上角那颗箭头只在有上一页时出现。
            // 左右各留同样宽的边距，标题才落在整张卡的中线上：只给左边留位的话，
            // 有箭头没箭头时标题会差半个箭头，翻页看得见它在跳。
            let row_h = 26.0;
            let (row, _) = ui.allocate_exact_size(
                egui::vec2(ui.available_width(), row_h),
                egui::Sense::hover(),
            );
            if draft.step > 0 {
                let slot = egui::Rect::from_min_size(row.min, egui::vec2(30.0, row_h));
                ui.scope_builder(egui::UiBuilder::new().max_rect(slot), |ui| {
                    if theme::back_button(ui).clicked() {
                        draft.step -= 1;
                    }
                });
            }
            let middle = egui::Rect::from_min_max(
                row.min + egui::vec2(30.0, 0.0),
                row.max - egui::vec2(30.0, 0.0),
            );
            ui.scope_builder(
                egui::UiBuilder::new()
                    .max_rect(middle)
                    .layout(egui::Layout::centered_and_justified(
                        egui::Direction::LeftToRight,
                    )),
                |ui| {
                    ui.label(
                        egui::RichText::new("版本升级")
                            .size(16.0)
                            .strong()
                            .color(theme::accent_strong()),
                    );
                },
            );
            // 页码贴着右沿画，不参与那行居中，免得把标题挤偏。
            ui.painter().text(
                row.right_center(),
                egui::Align2::RIGHT_CENTER,
                format!("第 {} / {} 步", draft.step + 1, UPGRADE_STEPS),
                egui::FontId::proportional(10.5),
                theme::TEXT_FAINT,
            );
            ui.add_space(2.0);
            // 翻页时整页内容横着滑进来：标题和页码留在原处，滑的只是「这一页问的东西」。
            let shift = egui::emath::TSTransform::from_translation(egui::vec2(slide_dx, 0.0));
            ui.scope(|ui| {
            ui.set_opacity(slide_alpha);
            ui.with_visual_transform(shift, |ui| {
            let hint = match draft.step {
                0 => format!(
                    "{} 当前使用 Minecraft {}。升级将新建一份实例，原实例保持不变。",
                    state.version, current
                ),
                1 => "新实例沿用原实例的加载器；如需纯原版，请开启上方的开关。".to_string(),
                2 if draft.vanilla => "新实例为纯原版，本页无需选择。".to_string(),
                2 => "勾选的模组将替换为新版本可用的最新版本；无法识别或新版本无可用版本的模组，将在升级完成后列出。".to_string(),
                3 => "存档、资源包、光影包与配置文件默认全部迁移。".to_string(),
                _ => "请核对以下内容。确认后开始下载，过程中可随时取消。".to_string(),
            };
            ui.label(egui::RichText::new(hint).size(11.5).color(theme::TEXT_WEAK));
            ui.add_space(12.0);

            // 一页只问一件事。整段仍套滚动区：短窗口里标题和底部按钮得留在屏幕内。
            let body_height = (ui.ctx().content_rect().height() - 210.0).max(150.0);
            egui::ScrollArea::vertical()
                .id_salt("manage-upgrade-body")
                .max_height(body_height)
                .auto_shrink([false, false])
                .show(ui, |ui| match draft.step {
                    0 => upgrade_step_target(ui, &mut draft, official, listing, &current),
                    1 => upgrade_step_loader(ui, &mut draft),
                    2 => upgrade_step_mods(ui, &mut draft),
                    3 => upgrade_picker(
                        ui,
                        &mut draft,
                        &[
                            CopyGroup::Worlds,
                            CopyGroup::Packs,
                            CopyGroup::Shaders,
                            CopyGroup::Config,
                        ],
                        "要迁移的存档与资源",
                    ),
                    _ => upgrade_step_confirm(ui, &draft, &current),
                });
            });
            });
            ui.add_space(10.0);

            let can_next = if last {
                draft.can_go(&current) && !busy
            } else {
                draft.step_ok(&current) && !busy
            };
            ui.horizontal(|ui| {
                if theme::dialog_button(ui, "取消", !busy, 92.0).clicked() {
                    dismissed = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (text, width) = if last {
                        ("开始升级", 140.0)
                    } else {
                        ("下一步", 108.0)
                    };
                    if theme::dialog_primary_button(ui, text, can_next, width).clicked() {
                        if last {
                            confirmed = true;
                        } else {
                            draft.step += 1;
                        }
                    }
                });
            });
        });
    // 弹出缩放只作用在已经画出来的图形上，不动输入：
    // 卡片收进来的那几帧仍然能点，只是位置错了零点几像素。
    theme::pop_layer(
        ctx,
        egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::unique("aicraft-manage-upgrade"),
        ),
        response.response.rect.center(),
        scale,
    );
    // 拉加载器版本是件异步事：对话框一直开着，让主界面去取。
    if let Some(kind) = draft.kind
        && !draft.target.trim().is_empty()
        && !draft.loading
        && !busy
        && draft.listed_for.as_ref() != Some(&(Some(kind), draft.target.clone()))
    {
        draft.loading = true;
        draft.version_error = None;
        action = Some(Action::LoadUpgradeLoaderVersions {
            kind,
            game_version: draft.target.clone(),
        });
    }

    // 点卡片外面不关：这一张要连问五个页面，填到第四页手滑点一下空白就得从头
    // 再来，代价和「点错了」不成比例。只有 Esc 还算「我想退出」——那是主动按的，
    // 而且这颗键在别处也一直是「关掉当前这层」的意思。
    if response.is_top_modal
        && !response.any_popup_open
        && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
    {
        dismissed = true;
    }
    if confirmed {
        return Some(Action::Upgrade(Box::new(UpgradeAsk {
            instance: state.version.clone(),
            to_game_version: draft.target.trim().to_string(),
            loader_kind: draft.kind,
            loader_version: Some(draft.loader_version.trim().to_string())
                .filter(|version| !version.is_empty()),
            picks: draft.ticked.clone(),
            vanilla_only: draft.vanilla,
        })));
    }
    if !dismissed {
        state.upgrade = Some(draft);
    }
    action
}

/// 第一页：升到哪一版。只列比现在高的正式版 —— 升级是往前走，把更低的
/// 版本摆在这里只会让人误以为是「更换游戏版本」那一栏。
fn upgrade_step_target(
    ui: &mut egui::Ui,
    draft: &mut UpgradeDraft,
    official: &[crate::versions::Entry],
    listing: bool,
    current: &str,
) {
    ui.label(
        egui::RichText::new("目标版本")
            .size(11.5)
            .color(theme::TEXT_WEAK),
    );
    ui.add_space(3.0);
    ui.horizontal(|ui| {
        let mut resp = ui.add(
            egui::TextEdit::singleline(&mut draft.query)
                .hint_text("搜索版本，例如 1.21")
                .desired_width(180.0),
        );
        theme::input_menu(&mut resp, &mut draft.query, false);
        // 开关只吃自己那一行的宽度（`switch` 内部是 available_width），
        // 塞进这个 horizontal 里会把它撑成整行高、把输入框挤到左边去，
        // 所以先量出标签宽，再把剩下那一截交给它。
        ui.add_space(6.0);
        let label = "显示快照版本";
        let label_w = ui
            .painter()
            .layout_no_wrap(
                label.to_owned(),
                egui::FontId::proportional(12.0),
                theme::TEXT,
            )
            .size()
            .x;
        let rest = (ui.available_width() - label_w - 8.0).max(64.0);
        ui.allocate_ui_with_layout(
            egui::vec2(rest, 26.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                if theme::switch(ui, label, draft.snapshots, true).clicked() {
                    draft.snapshots = !draft.snapshots;
                    // 快照掉出去之后，选中的那个可能已经不在列表里了 ——
                    // 留着它会让「下一步」带着一个看不见的版本往下走。
                    if !draft.snapshots && !release_here(official, &draft.target, current) {
                        draft.target.clear();
                    }
                }
            },
        );
    });
    ui.add_space(4.0);
    if official.is_empty() {
        if listing {
            // 取清单要几秒。空着一张脸在那儿等，玩家会以为按钮没反应；
            // 转起来才说明「在做事」。
            ui.horizontal(|ui| {
                ui.spinner();
                ui.add_space(2.0);
                ui.label(
                    egui::RichText::new("正在获取官方版本清单…")
                        .size(11.5)
                        .color(theme::TEXT_WEAK),
                );
            });
            ui.ctx().request_repaint();
        } else {
            ui.label(
                egui::RichText::new("尚未获取官方版本清单，请稍后重试。")
                    .size(11.0)
                    .color(theme::WARN),
            );
        }
        return;
    }
    let shown: Vec<&crate::versions::Entry> = official
        .iter()
        .filter(|e| {
            (e.kind == "release" || (draft.snapshots && e.kind == "snapshot"))
                && aicraft_core::upgrade::is_newer(&e.id, current)
                && draft.matches(&e.id)
        })
        .collect();
    if shown.is_empty() {
        let what = if draft.snapshots {
            "正式版或快照"
        } else {
            "正式版"
        };
        ui.label(
            egui::RichText::new(format!("没有高于 {} 的{}。", current, what))
                .size(11.0)
                .color(theme::TEXT_FAINT),
        );
        return;
    }
    // 一页只剩这一张列表了，可以把窗口的高度多给它一点。
    let list_height = (ui.ctx().content_rect().height() * 0.42).clamp(120.0, 260.0);
    // 外层 `manage-upgrade-body` 的条子已经占着右侧那条 12px 轨道，这里保持
    // 内展，免得两条滚动条叠在一起。
    ui.spacing_mut().scroll.bar_outer_margin = 0.0;
    egui::ScrollArea::vertical()
        .id_salt("manage-upgrade-list")
        .max_height(list_height)
        // 不跟着内容收窄：一收窄，滚动条就贴着最长的那个版本号立起来，
        // 正好压在上面。铺满整行，它才退到卡片边上。
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for entry in shown {
                let snapshot = entry.kind != "release";
                // 整行都能点，不只是圆点那十几像素。先占下整行、把底色铺上，
                // 再往里画字 —— 反过来先画字后铺底，底色就把字盖住了。
                let (rect, hit) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), 26.0),
                    egui::Sense::click(),
                );
                let hot = theme::hover_t(ui.ctx(), hit.id.with("hover"), hit.hovered());
                if hot > 0.0 {
                    ui.painter().rect_filled(
                        rect,
                        egui::CornerRadius::same(theme::RADIUS_CONTROL),
                        theme::hover_fill(egui::Color32::TRANSPARENT, theme::accent_soft(), hot),
                    );
                }
                let mut chosen = hit.clicked();
                ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
                    ui.horizontal_centered(|ui| {
                        if theme::radio(ui, draft.target == entry.id, &entry.id).clicked() {
                            chosen = true;
                        }
                        // 快照和正式版混在同一张表里，不标一句就分不出来 ——
                        // 它们长得一样，后果却差得远。
                        if snapshot {
                            theme::chip(ui, "快照");
                        }
                    });
                });
                if chosen {
                    draft.target = entry.id.clone();
                    // 版本换了，加载器那份清单也就不作数了。
                    draft.reset_loader_versions();
                }
                ui.add_space(2.0);
            }
        });
}

/// 第二页：新版本用哪个加载器。种类沿用原来那套（纯原版就还是纯原版），
/// 版本默认那一版下最新的稳定版，也可以自己挑一个旧的。
fn upgrade_step_loader(ui: &mut egui::Ui, draft: &mut UpgradeDraft) {
    // 开关放在这一页最上面：它是这一页的前提，先看到「装不装」再看到「装哪个」。
    ui.horizontal(|ui| {
        let label = "不安装加载器";
        let label_w = ui
            .painter()
            .layout_no_wrap(
                label.to_owned(),
                egui::FontId::proportional(12.0),
                theme::TEXT,
            )
            .size()
            .x;
        let rest = (ui.available_width() - label_w - 8.0).max(64.0);
        ui.allocate_ui_with_layout(
            egui::vec2(rest, 26.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                if theme::switch(ui, label, draft.vanilla, true).clicked() {
                    draft.vanilla = !draft.vanilla;
                    // 关掉开关就回到原实例那一套；开着就一直锁成纯原版。
                    draft.kind = if draft.vanilla { None } else { draft.base_kind };
                    draft.reset_loader_versions();
                }
            },
        );
    });
    ui.add_space(8.0);

    ui.add_space(4.0);
    if draft.kind.is_some() && !draft.vanilla {
        if draft.loading && draft.versions.is_empty() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.add_space(2.0);
                ui.label(
                    egui::RichText::new("正在获取版本…")
                        .size(11.5)
                        .color(theme::TEXT_WEAK),
                );
            });
            ui.ctx().request_repaint();
        } else if draft.versions.is_empty() {
            if draft.version_error.is_none() {
                ui.label(
                    egui::RichText::new("尚未获取此加载器的版本列表。")
                        .size(11.0)
                        .color(theme::TEXT_FAINT),
                );
            }
        } else {
            // 先把要画的行抄出来：列表借用着 `draft.versions`，
            // 一边遍历一边改 `draft.loader_version` 是借不过去的。
            // 只标「beta」这一种：Fabric 的 stable 标记其实只对最近一版为真，
            // 老版本一律 false，照它标「预览」会把 0.19.5 这种正经版本写成试验品。
            let shown: Vec<(String, bool)> = draft
                .versions
                .iter()
                .map(|entry| {
                    let beta = entry.version.to_lowercase().contains("beta");
                    (entry.version.clone(), beta)
                })
                .collect();
            if shown.is_empty() {
                ui.label(
                    egui::RichText::new("没有可用的版本。")
                        .size(11.0)
                        .color(theme::TEXT_FAINT),
                );
            } else {
                // 这一页比上一页多出「不安装加载器」那一行，得先把它的高度扣掉：
                // 按比例算的话短窗口里列表会把底下那句说明挤出滚动区。
                let list_height =
                    (ui.ctx().content_rect().height() - 290.0).clamp(88.0, 260.0);
                let mut picked: Option<String> = None;
                // 同上：外层 `manage-upgrade-body` 已在外侧占着轨道，这里保持内展。
                ui.spacing_mut().scroll.bar_outer_margin = 0.0;
                egui::ScrollArea::vertical()
                    .id_salt("manage-upgrade-loader-list")
                    .max_height(list_height)
                    // 和上一页同一个理由：铺满整行，滚动条才退到卡片边上。
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // 一行就是一个具体版本号，没有「让程序自己挑」那种行：
                        // 下拉框没了之后，玩家看得到列表，选哪个就是哪个。
                        for (version, beta) in &shown {
                            let text = version.clone();
                            let value = version.clone();
                            let beta = *beta;
                            let selected = draft.loader_version == value;
                            let (rect, hit) = ui.allocate_exact_size(
                                egui::vec2(ui.available_width(), 26.0),
                                egui::Sense::click(),
                            );
                            let hot =
                                theme::hover_t(ui.ctx(), hit.id.with("hover"), hit.hovered());
                            if hot > 0.0 {
                                ui.painter().rect_filled(
                                    rect,
                                    egui::CornerRadius::same(theme::RADIUS_CONTROL),
                                    theme::hover_fill(
                                        egui::Color32::TRANSPARENT,
                                        theme::accent_soft(),
                                        hot,
                                    ),
                                );
                            }
                            let mut chosen = hit.clicked();
                            ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
                                ui.horizontal_centered(|ui| {
                                    if theme::radio(ui, selected, &text).clicked() {
                                        chosen = true;
                                    }
                                    // 测试版和正式版混在一张表里，不标一句就分不出来。
                                    if beta {
                                        theme::chip(ui, "beta");
                                    }
                                });
                            });
                            if chosen {
                                picked = Some(value);
                            }
                            ui.add_space(2.0);
                        }
                    });
                if let Some(value) = picked {
                    draft.loader_version = value;
                }
            }
        }
    }
    if let Some(error) = &draft.version_error {
        ui.add_space(3.0);
        ui.label(egui::RichText::new(error).size(10.5).color(theme::WARN));
    }
    ui.add_space(6.0);
    let note = if draft.vanilla {
        "不安装加载器：模组不迁移，新实例为纯原版。"
    } else if draft.kind.is_some() {
        "默认为最新版本；旧版本的兼容范围各不相同，如不确定请保留默认选项。"
    } else {
        "纯原版不安装加载器，模组无法迁移；如需保留模组，请在上一页选择加载器。"
    };
    ui.label(egui::RichText::new(note).size(10.5).color(theme::TEXT_FAINT));
}

/// 最后一页：把这一趟要做的事摊开核对一遍。下载前最后一次反悔的机会。
fn upgrade_step_confirm(ui: &mut egui::Ui, draft: &UpgradeDraft, current: &str) {
    let (files, bytes) = draft.picked();
    let loader = if draft.vanilla {
        "纯原版（不安装加载器）".to_string()
    } else {
        match draft.kind {
        Some(kind) => {
            // 版本清单没取到时 `loader_version` 是空的，core 那边会自己挑最新一版。
            let version = draft.loader_version.trim();
            if version.is_empty() {
                format!("{} 最新版本", kind.label())
            } else {
                format!("{} {}", kind.label(), version)
            }
        }
        None => "纯原版".to_string(),
        }
    };
    let mut rows: Vec<(&str, String)> = vec![
        ("从", format!("Minecraft {}", current)),
        ("升级至", format!("Minecraft {}", draft.target)),
        ("加载器", loader),
    ];
    for group in CopyGroup::ALL {
        let count = draft
            .rows
            .iter()
            .filter(|row| row.group == group && draft.is_ticked(&path_key(&row.path)))
            .count();
        let total = draft.rows.iter().filter(|row| row.group == group).count();
        if total == 0 {
            continue;
        }
        // 没装加载器的时候模组根本不会过去：勾选状态还留着（开关一关掉就该
        // 还原），但这一页说的是「实际会发生什么」，不能照着勾选写。
        if draft.vanilla && group == CopyGroup::Mods {
            rows.push((group.label(), format!("{total} 项均不迁移（未安装加载器）")));
            continue;
        }
        let text = if count == total {
            format!("{} 项全部迁移", total)
        } else if count == 0 {
            format!("{total} 项均不迁移")
        } else {
            format!("{count} / {total} 项")
        };
        rows.push((group.label(), text));
    }

    egui::Frame::NONE
        .fill(theme::BG_BOTTOM)
        .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            for (label, value) in rows {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(label)
                            .size(10.5)
                            .color(theme::TEXT_FAINT),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(egui::RichText::new(value).size(12.0).color(theme::TEXT));
                    });
                });
                ui.add_space(4.0);
            }
        });
    ui.add_space(8.0);
    ui.label(
        egui::RichText::new(format!(
            "共 {} 个文件，{}。原实例不会被修改。",
            files,
            crate::human_size(bytes as f64)
        ))
        .size(10.5)
        .color(theme::TEXT_FAINT),
    );
}

/// 第三页：要带走的模组。
///
/// 上一页勾了「不安装加载器」的话，这一页就不该再让人勾模组了 —— 勾了也带不
/// 过去，摆一堆勾选框只会让人以为选了却不算数。留一句说明，把道理讲清楚。
fn upgrade_step_mods(ui: &mut egui::Ui, draft: &mut UpgradeDraft) {
    if draft.vanilla {
        let mods = draft
            .rows
            .iter()
            .filter(|row| row.group == CopyGroup::Mods)
            .count();
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(if mods == 0 {
                "原实例中没有模组，本页无需选择。".to_string()
            } else {
                format!("这 {} 个模组不会迁移，将保留在原实例中。", mods)
            })
            .size(12.0)
            .color(theme::TEXT),
        );
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(
                "纯原版无法加载模组，迁移后游戏将无法启动。如需保留这些模组，请返回上一页关闭「不安装加载器」。",
            )
            .size(11.0)
            .color(theme::TEXT_WEAK),
        );
        return;
    }
    upgrade_picker(ui, draft, &[CopyGroup::Mods], "要迁移的模组");
}

/// 升级对话框里那份按组摊开的勾选清单。只画传进来的这几组，空组不出现。
fn upgrade_picker(
    ui: &mut egui::Ui,
    draft: &mut UpgradeDraft,
    groups: &[CopyGroup],
    title: &str,
) {
    // 只算这一页画出来的那几组：模组页上写「5 个文件」会让人以为存档也在里面。
    let (files, bytes) = draft.rows.iter().fold((0usize, 0u64), |(files, bytes), row| {
        if groups.contains(&row.group) && draft.is_ticked(&path_key(&row.path)) {
            (files + row.files, bytes + row.bytes)
        } else {
            (files, bytes)
        }
    });
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(title)
                .size(11.5)
                .color(theme::TEXT_WEAK),
        );
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(format!("{} 个文件，{}", files, crate::human_size(bytes as f64)))
                .size(10.5)
                .color(theme::TEXT_FAINT),
        );
    });
    ui.add_space(3.0);

    if draft.rows.is_empty() {
        ui.label(
            egui::RichText::new("此实例中没有可迁移的内容。")
                .size(11.0)
                .color(theme::WARN),
        );
        return;
    }

    let mut changes: Vec<String> = Vec::new();
    // 同上：跟着窗口缩放，短窗口里也得让底下那颗按钮留在屏幕内。
    let picker_height = (ui.ctx().content_rect().height() * 0.48).clamp(140.0, 320.0);
    // 同上：外层 `manage-upgrade-body` 已在外侧占着轨道，这里保持内展。
    ui.spacing_mut().scroll.bar_outer_margin = 0.0;
    egui::ScrollArea::vertical()
        .id_salt("manage-upgrade-picker")
        .max_height(picker_height)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            egui::Frame::NONE
                .fill(theme::BG_BOTTOM)
                .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
                .inner_margin(egui::Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    for group in groups.iter().copied() {
                        let rows: Vec<&aicraft_core::upgrade::CopyItem> =
                            draft.rows.iter().filter(|row| row.group == group).collect();
                        // 没有这一类就不显示这一节：空标题只会让人以为漏了什么。
                        if rows.is_empty() {
                            continue;
                        }
                        ui.add_space(2.0);
                        ui.label(
                            egui::RichText::new(group.label())
                                .size(10.5)
                                .color(theme::TEXT_FAINT),
                        );
                        for row in rows {
                            let key = path_key(&row.path);
                            let mut on = draft.is_ticked(&key);
                            ui.horizontal(|ui| {
                                if theme::hand(ui.checkbox(&mut on, "")).changed() {
                                    changes.push(key.clone());
                                }
                                ui.add_space(2.0);
                                let label = if row.is_dir {
                                    format!("{}/", row.label)
                                } else {
                                    row.label.clone()
                                };
                                ui.label(egui::RichText::new(label).size(12.0).color(theme::TEXT));
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            egui::RichText::new(crate::human_size(row.bytes as f64))
                                                .size(10.5)
                                                .color(theme::TEXT_FAINT),
                                        );
                                        ui.add_space(8.0);
                                        ui.label(
                                            egui::RichText::new(format!("{} 个文件", row.files))
                                                .size(10.5)
                                                .color(theme::TEXT_FAINT),
                                        );
                                    },
                                );
                            });
                        }
                        ui.add_space(4.0);
                    }
                });
        });

    for key in changes {
        draft.toggle(&key);
    }
}

/// 勾选表里每一行要写的东西：路径、名字、版本跨度、盘上那个文件名。
///
/// 名字跟管理页列表里一个写法（有译名就「中文名（英文名）」），玩家在两处
/// 看到的得是同一个东西。同一个文件被扫到两次时只留第一条。
fn update_rows(updates: &[Check]) -> Vec<(PathBuf, String, String, String)> {
    let mut rows: Vec<(PathBuf, String, String, String)> = Vec::new();
    for check in updates {
        if rows.iter().any(|(path, ..)| path == &check.path) {
            continue;
        }
        let chinese = check
            .slug
            .as_deref()
            .and_then(aicraft_core::modzh::chinese_name);
        let english = check.title.clone().unwrap_or_else(|| {
            aicraft_core::instance::mod_display_name(&check.filename).to_string()
        });
        let name = match chinese {
            Some(zh) => format!("{}（{}）", zh, english),
            None => english,
        };
        let version = format!(
            "{} → {}",
            check.current.as_deref().unwrap_or("当前版本"),
            check
                .latest
                .as_ref()
                .map(|l| l.version_number.as_str())
                .unwrap_or("最新版本")
        );
        rows.push((check.path.clone(), name, version, check.filename.clone()));
    }
    rows
}

/// 「全部更新」那张勾选表：列出所有可更新的模组，默认全勾，玩家可以挑。
///
/// 勾选状态存的是**路径**（`State::update_pick`），不是 `Check` 本身：
/// 对话框开着的时候后台可能刚重扫过一遍磁盘，`Check` 里的 `latest` 会换，
/// 但「玩家勾了哪个文件」这件事只跟路径有关。真更新时再按路径回 `updates`
/// 里捞当前那一份，捞不到就跳过 —— 那个模组可能已经被手动换掉了。
fn update_dialog(ctx: &egui::Context, state: &mut State, busy: bool) -> Option<Action> {
    let mut picked = state.update_pick.take()?;
    let mut dismissed = false;
    let mut confirmed = false;

    let rows = update_rows(&state.updates);
    // 勾中的那些如果在 `updates` 里已经找不到了（刚被更新过），顺手剔掉，
    // 免得确认之后去更新一个不存在的条目。
    picked.retain(|path| rows.iter().any(|(row, ..)| row == path));

    let total = rows.len();
    let mut changes: Vec<PathBuf> = Vec::new();
    let response = egui::Modal::new(egui::Id::unique("aicraft-manage-update"))
        .frame(theme::dialog_frame())
        .show(ctx, |ui| {
            ui.set_width(460.0);
            ui.label(
                egui::RichText::new("全部更新")
                    .size(16.0)
                    .strong()
                    .color(theme::TEXT),
            );
            ui.add_space(2.0);
            ui.label(
                egui::RichText::new("以下模组均有新版本；取消勾选的模组本次不更新。")
                .size(11.5)
                .color(theme::TEXT_WEAK),
            );
            ui.add_space(10.0);

            // 全选 / 全不选：十几个模组一个个点太累，而这张表的存在意义就是
            // 「多半全要、少数几个先留着」。
            ui.horizontal(|ui| {
                let all = !rows.is_empty() && picked.len() == total;
                if theme::small_ghost_button(ui, if all { "全不选" } else { "全选" }, !busy, 68.0)
                    .clicked()
                {
                    picked = if all {
                        Vec::new()
                    } else {
                        rows.iter().map(|(path, ..)| path.clone()).collect()
                    };
                }
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(format!("已选 {} / {}", picked.len(), total))
                        .size(10.5)
                        .color(theme::TEXT_FAINT),
                );
            });
            ui.add_space(6.0);

            // 高度跟着内容走：两个模组时表只有两行高，不该在底下留一大片白。
            // 模组多到超过上限才出滚动条 —— 那时留白反而成了「还有更多」的暗示。
            let list_height = (ctx.content_rect().height() * 0.44).clamp(120.0, 340.0);
            egui::ScrollArea::vertical()
                .id_salt("manage-update-picker")
                .max_height(list_height)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    egui::Frame::NONE
                        .fill(theme::BG_BOTTOM)
                        .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
                        .inner_margin(egui::Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            for (path, name, version, filename) in &rows {
                                let mut on = picked.contains(path);
                                ui.horizontal(|ui| {
                                    if theme::hand(ui.checkbox(&mut on, "")).changed() {
                                        changes.push(path.clone());
                                    }
                                    ui.add_space(2.0);
                                    ui.vertical(|ui| {
                                        ui.label(
                                            egui::RichText::new(name)
                                                .size(12.0)
                                                .color(theme::TEXT),
                                        );
                                        // 第二行写「从哪版到哪版」和盘上那个文件名：
                                        // 光看名字认不出是哪一个 jar，尤其装了同一
                                        // 个模组的两个分支时。
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(format!(
                                                    "{} · {}",
                                                    version, filename
                                                ))
                                                .size(10.5)
                                                .color(theme::TEXT_FAINT),
                                            )
                                            .truncate(),
                                        );
                                    });
                                });
                                ui.add_space(4.0);
                            }
                        });
                });
            ui.add_space(12.0);

            // 确认键摆在左下角（玩家要求的位置），取消跟着它右边。
            // 底下这条留一句「会装什么」：更新是改盘的事，点了就不该有疑问。
            let can_go = !busy && !picked.is_empty();
            ui.horizontal(|ui| {
                if theme::dialog_primary_button(ui, "更新选中的", can_go, 120.0).clicked() {
                    confirmed = true;
                }
                ui.add_space(8.0);
                if theme::dialog_button(ui, "取消", !busy, 84.0).clicked() {
                    dismissed = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if picked.is_empty() {
                        ui.label(
                            egui::RichText::new("未选择任何项")
                                .size(10.5)
                                .color(theme::TEXT_FAINT),
                        );
                    } else {
                        ui.label(
                            egui::RichText::new(format!("将替换 {} 个文件", picked.len()))
                                .size(10.5)
                                .color(theme::TEXT_FAINT),
                        );
                    }
                });
            });
        });

    if response.should_close() {
        dismissed = true;
    }
    for path in changes {
        if let Some(at) = picked.iter().position(|p| p == &path) {
            picked.remove(at);
        } else {
            picked.push(path);
        }
    }

    if confirmed && !picked.is_empty() {
        Some(Action::UpdatePicked(picked))
    } else {
        if !dismissed {
            state.update_pick = Some(picked);
        }
        None
    }
}
/// 删除确认：删的可能是存档，一律再问一次。
fn confirm_delete(ctx: &egui::Context, state: &mut State, busy: bool) -> Option<Action> {
    let path = state.pending_delete.clone()?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("此项")
        .to_string();
    let is_dir = path.is_dir();
    let lines: &[&str] = if is_dir {
        &["整个文件夹将一并删除，且无法恢复。"]
    } else {
        &["此文件将被删除，且无法恢复。"]
    };
    let ask = theme::Confirm {
        id: "aicraft-manage-delete",
        title: "删除此项？",
        subject: Some(&name),
        lines,
        danger: true,
        warn: true,
        confirm: "删除",
        width: 370.0,
    };
    match theme::confirm_dialog(ctx, busy, ask) {
        theme::Answer::Confirmed => {
            state.pending_delete = None;
            Some(Action::Delete(path))
        }
        theme::Answer::Dismissed => {
            state.pending_delete = None;
            None
        }
        theme::Answer::Pending => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blank_jvm_line_says_there_is_nothing_extra() {
        assert_eq!(jvm_preview("   "), "（没有额外参数）");
    }

    #[test]
    fn every_jvm_argument_gets_its_own_line() {
        let text = jvm_preview("-Xmx2G   -XX:+UseG1GC");
        assert_eq!(text, "-Xmx2G\n-XX:+UseG1GC");
    }

    #[test]
    fn a_long_jvm_line_stops_after_a_few_arguments_and_says_how_many_are_left() {
        let args: Vec<String> = (0..12).map(|i| format!("-Dk{}={}", i, i)).collect();
        let text = jvm_preview(&args.join(" "));
        let lines: Vec<&str> = text.lines().collect();
        // 前 8 个参数一人一行，最后一行只说还剩几个。
        assert_eq!(lines.len(), JVM_PREVIEW_LINES + 1);
        assert_eq!(lines[0], "-Dk0=0");
        assert!(lines[JVM_PREVIEW_LINES].contains("另有 4 个参数"));
    }

    #[test]
    fn every_section_has_a_label() {
        let labels: Vec<&str> = Section::ALL.iter().map(|s| s.label()).collect();
        assert_eq!(
            labels,
            vec!["概览", "游戏设置", "模组", "资源包", "光影包", "存档", "备份"]
        );
    }

    #[test]
    fn a_change_game_draft_starts_on_the_version_it_is_on() {
        let draft = ChangeGameDraft::new("1.20.1");
        // 一进来就选中现在这一版：默认值不能是「随便换一个」，那是玩家自己
        // 要按下去的决定。
        assert_eq!(draft.target, "1.20.1");
        assert!(!draft.changed("1.20.1"));
        // 只认「换了没有」，不认「换得对不对」——那是玩家自己挑的。
        assert!(draft.changed("1.21.1"));
    }

    #[test]
    fn a_change_game_draft_filters_by_what_is_typed() {
        let mut draft = ChangeGameDraft::new("1.20.1");
        // 空搜索框什么都不筛。
        assert!(draft.matches("1.21.5"));
        draft.query = " 1.20 ".to_string();
        assert!(draft.matches("1.20.1"));
        assert!(!draft.matches("1.21.5"));
        // 搜索框只筛列表，不动选中项：输入到一半不该把玩家已经挑好的版本换掉。
        assert_eq!(draft.target, "1.20.1");
        assert!(!draft.changed("1.20.1"));
    }

    fn entry(name: &str, files: usize, bytes: u64, default_on: bool) -> aicraft_core::packexport::ExportEntry {
        aicraft_core::packexport::ExportEntry {
            name: name.to_string(),
            files,
            bytes,
            is_dir: true,
            default_on,
        }
    }

    #[test]
    fn an_export_draft_starts_from_the_instance_name() {
        let rows = vec![entry("mods", 3, 300, true), entry("saves", 1, 10, false)];
        let draft = ExportDraft::new("26.3-Fabric", rows);
        assert_eq!(draft.name, "26.3-Fabric");
        assert_eq!(draft.version, "1.0.0");
        assert_eq!(draft.format, ExportFormat::Modrinth);
        assert!(draft.usable());
    }

    #[test]
    fn an_export_draft_needs_a_name() {
        let mut draft = ExportDraft::new("x", vec![entry("mods", 1, 1, true)]);
        draft.name = "   ".to_string();
        assert!(!draft.usable(), "只有空格也算没填");
    }

    #[test]
    fn only_the_default_entries_start_ticked() {
        let rows = vec![
            entry("mods", 3, 300, true),
            entry("config", 2, 20, true),
            entry("saves", 1, 10, false),
            entry("logs", 4, 40, false),
        ];
        let draft = ExportDraft::new("x", rows);
        assert!(draft.is_ticked("mods"));
        assert!(draft.is_ticked("config"));
        assert!(!draft.is_ticked("saves"), "存档是导出者自己的，默认不带走");
        assert!(!draft.is_ticked("logs"));
        // 统计只算勾中的那些。
        assert_eq!(draft.picked(), (5, 320));
    }

    #[test]
    fn an_export_needs_at_least_one_tick() {
        let rows = vec![entry("mods", 1, 1, false)];
        let mut draft = ExportDraft::new("x", rows);
        assert!(draft.ticked.is_empty());
        assert!(!draft.can_export(), "一个文件都没勾，导出来是个空包");
        draft.toggle("mods");
        assert!(draft.can_export());
        draft.toggle("mods");
        assert!(!draft.can_export(), "再点一下又回到空包");
    }

    #[test]
    fn exporting_is_described_for_the_log() {
        let action = Action::ExportPack {
            format: ExportFormat::Hmcl,
            name: "我的整合包".to_string(),
            version: "1.2.0".to_string(),
            include: vec!["mods".to_string(), "config".to_string()],
        };
        assert_eq!(
            action.describe(),
            "管理页：导出 HMCL 整合包（我的整合包 1.2.0，带上 mods、config）"
        );
    }

    #[test]
    fn saving_the_game_settings_is_described_for_the_log() {
        // 沿用全局那一支只有一句话，不列明细。
        let following = Action::SaveGameConfig(Box::new(
            aicraft_core::instancecfg::InstanceConfig {
                follow_global: true,
                ..aicraft_core::instancecfg::InstanceConfig::default()
            },
        ));
        assert_eq!(following.describe(), "管理页：游戏设置改为沿用全局");

        // 单独一套要把四项都点出来：排查时对着日志就知道玩家到底存了什么。
        let own = Action::SaveGameConfig(Box::new(aicraft_core::instancecfg::InstanceConfig {
            follow_global: false,
            auto_memory: false,
            max_memory_mb: 6144,
            java_path: None,
            tune_jvm: false,
            window_mode: aicraft_core::WindowMode::Fixed,
            window_width: 1600,
            window_height: 900,
            ..aicraft_core::instancecfg::InstanceConfig::default()
        }));
        assert_eq!(
            own.describe(),
            "管理页：游戏设置改为单独一套（内存 6144 MiB，窗口 1600 × 900，Java 自动，JVM 调优关闭）"
        );
    }

    #[test]
    fn the_game_section_is_not_a_file_list() {
        // 它没有「共 N 个」「打开文件夹」「刷新」这些概念，导航后面也不该跟计数。
        assert!(!Section::Game.has_files());
        assert_eq!(Section::Game.label(), "游戏设置");
    }

    fn runtime(major: u32, version: &str) -> aicraft_core::java::JavaRuntime {
        aicraft_core::java::JavaRuntime {
            path: PathBuf::from(format!("C:\\Java\\jdk-{}\\bin\\javaw.exe", major)),
            major_version: major,
            version_string: version.to_string(),
            is_64bit: true,
            source: "手动添加".to_string(),
        }
    }

    /// 造一份只有一个版本的目录，清单里声明需要的 Java 主版本。
    fn instance_with_java(required: u32) -> aicraft_core::testutil::TempDir {
        let dir = aicraft_core::testutil::fresh_dir("manage-auto-java");
        let version = dir.join("versions").join("test");
        std::fs::create_dir_all(&version).unwrap();
        let text = format!(
            r#"{{"id":"test","mainClass":"a.B","javaVersion":{{"majorVersion":{}}}}}"#,
            required
        );
        std::fs::write(version.join("test.json"), text).unwrap();
        dir
    }

    #[test]
    fn no_instance_means_no_answer_about_java() {
        // 一个版本都没有时，连清单都没有，别硬猜一个数字出来。
        let lists = [runtime(21, "21.0.4")];
        let auto = auto_java(Path::new("C:\\none"), "", Some(&lists));
        assert_eq!(auto.text, "自动选择");
    }

    #[test]
    fn an_exact_match_is_named_in_the_dropdown() {
        let dir = instance_with_java(21);
        let lists = [runtime(25, "25.0.4"), runtime(21, "21.0.4")];
        let auto = auto_java(&dir, "test", Some(&lists));
        // 清单要 21，本机正好有 21：挑的是 21，不是版本号更大的 25。
        assert_eq!(auto.text, "自动选择 · Java 21");
    }

    #[test]
    fn a_missing_version_is_announced_with_the_stand_in() {
        // 要 17、本机只有 21：界面上只说实际会用的那个（21），不提「顶替」——
        // 这句话写在设置里只会让人以为启动器出了什么问题。
        let dir = instance_with_java(17);
        let lists = [runtime(21, "21.0.4")];
        let auto = auto_java(&dir, "test", Some(&lists));
        assert_eq!(auto.text, "自动选择 · Java 21");
    }

    #[test]
    fn nothing_usable_is_said_out_loud() {
        let dir = instance_with_java(21);
        let lists = [runtime(8, "1.8.0_451")];
        let auto = auto_java(&dir, "test", Some(&lists));
        assert_eq!(auto.text, "自动选择 · 缺 Java 21");
    }

    #[test]
    fn a_version_still_being_scanned_says_nothing_it_cannot_prove() {
        let dir = instance_with_java(17);
        let auto = auto_java(&dir, "test", None);
        // 扫描没回来时还不知道会落到哪一个，就老实写「自动选择」。
        assert_eq!(auto.text, "自动选择");
    }

    #[test]
    fn a_broken_manifest_falls_back_to_the_plain_text() {
        // 父版本没装、清单读不出来时不该猜：那种情况启动会先报别的错。
        let dir = aicraft_core::testutil::fresh_dir("manage-auto-java-broken");
        let lists = [runtime(21, "21.0.4")];
        let auto = auto_java(&dir, "missing", Some(&lists));
        assert_eq!(auto.text, "自动选择");
    }

    #[test]
    fn a_freshly_opened_instance_expects_to_go_back_to_the_version_list() {
        // 来路默认是「版本列表」：只有从首页那颗齿轮进来时，调用方才会
        // 把 `from_home` 改成 true。反过来忘了改，返回按钮也只是回到版本
        // 列表——错得温和，不会把人送去一个没打算去的地方。
        let tmp = aicraft_core::testutil::fresh_dir("manage-from-home");
        std::fs::create_dir_all(tmp.join("versions").join("26.3")).unwrap();
        let state = State::new(&tmp, "26.3");
        assert!(!state.from_home);
    }

    /// 进管理页时左栏宽度要从主界面的 146 起跑、到本页的 178 收住，
    /// 栏里的文字从完全透明淡入到完全可见；关掉动画则一步到位。
    #[test]
    fn the_manage_sidebar_starts_at_the_main_width_and_settles_at_its_own() {
        let tmp = aicraft_core::testutil::fresh_dir("manage-nav-width-entrance");
        std::fs::create_dir_all(tmp.join("versions").join("26.3")).unwrap();
        let ctx = egui::Context::default();
        let mut state = State::new(&tmp, "26.3");
        assert!(
            state.nav_enter.running(),
            "进管理页时左栏宽度过渡应当已经起跑"
        );
        let first = nav_entering_now(&mut state, true, &ctx);
        assert_eq!(first, NAV_ENTER_FROM, "第一帧应当和主界面导航一样宽（146）、文字完全透明");
        // 半途：宽与文字都在走，读到用来接手的当前宽度就是这一帧的宽度。
        state.nav_enter =
            theme::NavTween::at(NAV_ENTER_FROM, NAV_SETTLED, theme::NAV_WIDTH_SECS / 2.0);
        let mid = nav_entering_now(&mut state, true, &ctx);
        assert!(
            mid.width > crate::NAV_WIDTH && mid.width < NAV_WIDTH,
            "半程宽度该在 146 与 178 之间：{}",
            mid.width
        );
        assert!(
            mid.content_alpha > 0.0 && mid.content_alpha < 1.0,
            "半程文字该是半可见：{}",
            mid.content_alpha
        );
        assert_eq!(nav_width_now(&state), mid.width, "中途被叫回时该读到这一帧的宽度");
        // 演完之后槽被清掉，直接是终态宽度。
        state.nav_enter =
            theme::NavTween::at(NAV_ENTER_FROM, NAV_SETTLED, theme::NAV_WIDTH_SECS + 0.05);
        let settled = nav_entering_now(&mut state, true, &ctx);
        assert_eq!(settled, NAV_SETTLED, "落位后该是 178、文字完全可见");
        assert!(!state.nav_enter.running(), "演完要把时钟清掉");
        assert_eq!(nav_width_now(&state), NAV_WIDTH, "站定后的宽度就是本页的 178");

        // 关掉动画：第一帧就是 178、文字完全可见，不留半宽或半透明的中间态。
        let mut instant = State::new(&tmp, "26.3");
        assert!(instant.nav_enter.running());
        let off = nav_entering_now(&mut instant, false, &ctx);
        assert_eq!(off, NAV_SETTLED, "关掉动画时该直接是 178、文字完全可见");
        assert!(!instant.nav_enter.running(), "关掉动画要把时钟清掉");
    }

    /// 把管理页真画一遍：左栏第一帧只有底板、看不见任何字；半途文字露出一部分；
    /// 落位与关掉动画时文字完全可见。底板本身始终实心，不跟着变透明。
    #[test]
    fn the_manage_sidebar_text_fades_in_instead_of_swapping_in_one_frame() {
        let tmp = aicraft_core::testutil::fresh_dir("manage-nav-text-fade");
        std::fs::create_dir_all(tmp.join("versions").join("26.3")).unwrap();
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1100.0, 760.0));

        // 画一帧管理页，返回左栏里看得见的顶点颜色（只数栏内，不算底板四角）
        // 以及左栏有没有画出底板。
        let painted_in_nav =
            |animate: bool, nav_enter: Option<theme::NavTween>| -> (Vec<egui::Color32>, bool) {
                let mut state = State::new(&tmp, "26.3");
                state.nav_enter =
                    nav_enter.unwrap_or_else(|| theme::NavTween::settled(NAV_SETTLED));
                let settings = aicraft_core::settings::Settings {
                    animate_ui: animate,
                    ..aicraft_core::settings::Settings::default()
                };
                let mut java = crate::settings::JavaScan::default();
                let mut icons = crate::icons::Cache::default();
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ui| {
                        page(
                            ui,
                            &mut state,
                            &tmp,
                            &settings,
                            &mut java,
                            &mut icons,
                            &[],
                            false,
                            false,
                        );
                    },
                );
                out.textures_delta.clear();
                // 左栏的图形裁剪框不会越过栏的右沿；正文从栏右边开始，分开收。
                let mut any_panel = false;
                let nav_shapes: Vec<_> = out
                    .shapes
                    .into_iter()
                    .filter(|s| s.clip_rect.max.x <= NAV_WIDTH + 1.0)
                    .inspect(|s| {
                        if let egui::epaint::Shape::Rect(r) = &s.shape
                            && r.fill == theme::panel()
                        {
                            any_panel = true;
                        }
                    })
                    .collect();
                let mut visible = Vec::new();
                for clipped in ctx.tessellate(nav_shapes, 1.0) {
                    // 用这一帧左栏实际的裁剪框定位边沿：起步帧栏宽是 146，
                    // 并不是终态的 178。
                    let left = clipped.clip_rect.min.x;
                    let right = clipped.clip_rect.max.x;
                    if let egui::epaint::Primitive::Mesh(mesh) = clipped.primitive {
                        for v in mesh.vertices {
                            // 底板是个大矩形，顶点只在四角与边沿；落在栏内的是字与控件。
                            // 让开边沿的 3px，免得把底板抗锯齿的边缘顶点数进去。
                            if v.pos.x > left + 3.0 && v.pos.x < right - 3.0 && v.color.a() > 0 {
                                visible.push(v.color);
                            }
                        }
                    }
                }
                (visible, any_panel)
            };

        // 起步帧：底板在，字一个都看不见。
        let (first, panel_at_start) =
            painted_in_nav(true, Some(theme::NavTween::starting(NAV_ENTER_FROM, NAV_SETTLED)));
        assert!(panel_at_start, "第一帧左栏底板该照常画出来");
        assert!(
            first.is_empty(),
            "第一帧左栏不该看得见任何字，实际 {} 个顶点",
            first.len()
        );

        // 中途：字露出来了，但还没到完全不透明。
        let (mid, _) = painted_in_nav(
            true,
            Some(theme::NavTween::at(
                NAV_ENTER_FROM,
                NAV_SETTLED,
                theme::NAV_WIDTH_SECS / 2.0,
            )),
        );
        assert!(!mid.is_empty(), "中途左栏文字该已经露出来");
        assert!(
            mid.iter().any(|c| c.a() > 0 && c.a() < 255),
            "中途文字该是半透明"
        );
        assert!(
            mid.iter().all(|c| c.a() < 255),
            "中途不该有已经完全不透明的字"
        );

        // 落位：字全出来、完全不透明。
        let (settled, _) = painted_in_nav(true, None);
        assert!(
            settled.len() >= mid.len(),
            "落位后不该比中途画得更少：中途 {}，落位 {}",
            mid.len(),
            settled.len()
        );
        assert_eq!(
            settled.iter().map(|c| c.a()).max(),
            Some(255),
            "落位后左栏文字该完全不透明"
        );

        // 关掉动画：第一帧就直接和落位一样，字全可见。
        let (instant, _) = painted_in_nav(
            false,
            Some(theme::NavTween::starting(NAV_ENTER_FROM, NAV_SETTLED)),
        );
        assert_eq!(instant.len(), settled.len(), "关掉动画该直接显示全部内容");
        assert_eq!(
            instant.iter().map(|c| c.a()).max(),
            Some(255),
            "关掉动画时左栏文字该完全不透明"
        );
    }

    #[test]
    fn the_more_group_starts_folded() {
        // 「浏览更多」默认收着：它底下是日志目录这类偶尔才去一次的东西，
        // 常驻展开会把侧栏撑长，把常用那几栏往下推。
        let tmp = aicraft_core::testutil::fresh_dir("manage-more-folded");
        std::fs::create_dir_all(tmp.join("versions").join("26.3")).unwrap();
        let state = State::new(&tmp, "26.3");
        assert!(!state.more_open);
    }

    #[test]
    fn the_more_group_lists_the_five_folders_in_order() {
        // 展开之后五行依次是：游戏日志、崩溃日志、游戏目录、配置文件、游戏截图。
        // 前两项是早就有的，位置不能动（玩家已经按那个位置在点）；后三项按
        // 「先查问题、再找东西」接在后面。
        let tmp = aicraft_core::testutil::fresh_dir("manage-more-rows");
        let vdir = tmp.join("versions").join("26.3");
        for sub in ["logs", "config", "screenshots"] {
            std::fs::create_dir_all(vdir.join(sub)).unwrap();
        }
        let state = State::new(&tmp, "26.3");
        assert_eq!(state.root, vdir);
        let rows = more_rows(&state.root);
        let labels: Vec<&str> = rows.iter().map(|row| row.label).collect();
        assert_eq!(
            labels,
            vec!["游戏日志", "崩溃日志", "游戏目录", "配置文件", "游戏截图"]
        );
        // 落点：日志认 `logs/`，其余三项就是游戏目录自己与它底下那两个。
        assert_eq!(rows[0].dir, Some(vdir.join("logs")));
        assert_eq!(rows[1].dir, None, "没有崩溃报告时这一项该灰着");
        assert_eq!(rows[2].dir, Some(vdir.clone()));
        assert_eq!(rows[3].dir, Some(vdir.join("config")));
        assert_eq!(rows[4].dir, Some(vdir.join("screenshots")));
        // 审计文案沿用原来的口吻：前两项一个字都没改，后三项照同一个句式写。
        let audits: Vec<&str> = rows.iter().map(|row| row.audit).collect();
        assert_eq!(
            audits,
            vec![
                "管理页：打开日志目录",
                "管理页：打开崩溃日志目录",
                "管理页：打开游戏目录",
                "管理页：打开配置文件目录",
                "管理页：打开游戏截图目录",
            ]
        );
    }

    #[test]
    fn shared_instances_browse_the_game_root() {
        // 共享模式下游戏把东西写在 `.minecraft` 根里，`State::root` 也该指那儿：
        // 新加的三项不能绕过它自己去拼版本目录。
        let tmp = aicraft_core::testutil::fresh_dir("manage-more-shared");
        std::fs::create_dir_all(tmp.join("versions").join("1.20.1")).unwrap();
        for sub in ["logs", "config", "screenshots"] {
            std::fs::create_dir_all(tmp.join(sub)).unwrap();
        }
        let state = State::new(&tmp, "1.20.1");
        assert!(state.shared);
        assert_eq!(state.root, tmp.to_path_buf());
        let rows = more_rows(&state.root);
        assert_eq!(rows[2].dir, Some(tmp.to_path_buf()));
        assert_eq!(rows[3].dir, Some(tmp.join("config")));
        assert_eq!(rows[4].dir, Some(tmp.join("screenshots")));
    }

    #[test]
    fn a_missing_browse_folder_is_greyed_out_and_not_created() {
        // 目录还没生成时（实例刚建、游戏没跑过），那一行仍在但点不动；判断
        // 过程本身也不能把 `config/`、`screenshots/` 建出来 —— 「浏览更多」是
        // 入口，不是安装步骤。
        let tmp = aicraft_core::testutil::fresh_dir("manage-more-missing");
        let vdir = tmp.join("versions").join("26.3");
        std::fs::create_dir_all(&vdir).unwrap();
        // 有这个标记才算隔离实例，`State::root` 才会落在版本目录上。
        std::fs::write(vdir.join("options.txt"), "fov:70").unwrap();
        let state = State::new(&tmp, "26.3");
        let rows = more_rows(&state.root);
        assert_eq!(
            rows[2].dir,
            Some(vdir.clone()),
            "实例目录本身在，游戏目录可点"
        );
        assert_eq!(rows[3].dir, None);
        assert_eq!(rows[4].dir, None);
        assert!(!vdir.join("config").exists(), "判定不该把目录建出来");
        assert!(!vdir.join("screenshots").exists(), "判定不该把目录建出来");

        // 目录出现之后同一份状态立刻就能点：每帧现算，不缓存旧结论。
        std::fs::create_dir_all(vdir.join("config")).unwrap();
        std::fs::create_dir_all(vdir.join("screenshots")).unwrap();
        let rows = more_rows(&state.root);
        assert_eq!(rows[3].dir, Some(vdir.join("config")));
        assert_eq!(rows[4].dir, Some(vdir.join("screenshots")));
    }

    #[test]
    fn new_state_picks_up_the_instance_own_game_settings() {
        let tmp = aicraft_core::testutil::fresh_dir("manage-gamecfg");
        let vdir = tmp.join("versions").join("26.3");
        std::fs::create_dir_all(&vdir).unwrap();
        std::fs::write(
            vdir.join("26.3.json"),
            r#"{"id":"26.3","mainClass":"a.B","libraries":[]}"#,
        )
        .unwrap();
        let config = aicraft_core::instancecfg::InstanceConfig {
            follow_global: false,
            auto_memory: false,
            max_memory_mb: 6144,
            jvm_args: "-XX:+UseG1GC".to_string(),
            java_path: None,
            tune_jvm: false,
            window_mode: aicraft_core::WindowMode::Fixed,
            window_width: 1920,
            window_height: 1080,
            from_pack: false,
        };
        aicraft_core::instancecfg::save(&tmp, "26.3", &config).unwrap();

        let state = State::new(&tmp, "26.3");
        assert!(!state.game.follow_global);
        assert_eq!(state.game.memory_mb(), 6144);
        // 窗口与 JVM 调优也要一起读回来，不能只认内存和 Java。
        assert_eq!(state.game.window_mode, aicraft_core::WindowMode::Fixed);
        assert_eq!(
            (state.game.window_width, state.game.window_height),
            (1920, 1080)
        );
        assert!(!state.game.tune_jvm);
    }

    #[test]
    fn new_state_reads_the_instance_layout() {
        let tmp = aicraft_core::testutil::fresh_dir("manage-new");
        let vdir = tmp.join("versions").join("26.3");
        std::fs::create_dir_all(vdir.join("mods")).unwrap();
        std::fs::create_dir_all(vdir.join("saves").join("世界")).unwrap();
        std::fs::write(
            vdir.join("26.3.json"),
            r#"{"id":"26.3","inheritsFrom":"1.20.1"}"#,
        )
        .unwrap();
        std::fs::write(vdir.join("26.3.jar"), b"x").unwrap();
        std::fs::write(vdir.join("mods").join("sodium.jar"), b"123").unwrap();

        let state = State::new(&tmp, "26.3");
        assert_eq!(state.mc_version, "1.20.1");
        assert!(!state.shared);
        assert_eq!(state.mods.len(), 1);
        assert_eq!(state.saves.len(), 1);
        assert!(state.loader.is_none());
        assert_eq!(state.count(Section::Mods), 1);
        assert_eq!(state.count(Section::Loader), 0);
    }

    #[test]
    fn a_missing_parent_is_noticed_and_one_that_is_installed_is_left_alone() {
        let tmp = aicraft_core::testutil::fresh_dir("manage-parent");
        let child = tmp.join("versions").join("26.3-Fabric");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::write(
            child.join("26.3-Fabric.json"),
            r#"{"id":"26.3-Fabric","inheritsFrom":"26.3"}"#,
        )
        .unwrap();

        // 父版本不在盘上：这时候才该提示「缺底座」，界面上才会出现压平按钮。
        let state = State::new(&tmp, "26.3-Fabric");
        assert_eq!(state.missing_parent.as_deref(), Some("26.3"));

        // 把父版本装上：一切正常，不该再为它占一行。
        let parent = tmp.join("versions").join("26.3");
        std::fs::create_dir_all(&parent).unwrap();
        std::fs::write(parent.join("26.3.json"), r#"{"id":"26.3"}"#).unwrap();
        let state = State::new(&tmp, "26.3-Fabric");
        assert!(state.missing_parent.is_none());
    }

    #[test]
    fn only_the_mods_column_offers_updates() {
        // 更新按钮与图标同一个前提：只有模组那一栏才有「下一个版本」这个概念。
        // 资源包和存档在 Modrinth 上没有对应记录，画了也是空的。
        let src = include_str!("manage.rs");
        assert!(src.contains("state.section == Section::Mods"));
        assert!(src.contains("Action::CheckUpdates"));
        // 「全部更新」不再是「闷头全换」：它开一张勾选表，点头之后才动盘。
        assert!(src.contains("Action::UpdatePicked"));
    }

    #[test]
    fn the_header_leaves_update_progress_to_the_floating_task_window() {
        // 实机反馈：有了悬浮任务窗口 / 左下角徽标后，页头不再画「正在检查更新…」的内联转圈与文字；
        // `update_busy` 字段仍保留（禁用按钮与收尾），`update_notice`（完成 / 取消 / 失败提示）照常显示。
        let tmp = aicraft_core::testutil::fresh_dir("manage-header-update-busy");
        let vdir = tmp.join("versions").join("26.3");
        std::fs::create_dir_all(&vdir).unwrap();
        std::fs::write(vdir.join("26.3.json"), r#"{"id":"26.3"}"#).unwrap();
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 700.0));
        let mut state = State::new(&tmp, "26.3");
        state.section = Section::Mods;
        let draw = |state: &mut State| -> egui::FullOutput {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    ui.set_width(720.0);
                    header_row(ui, state, false);
                },
            );
            out.textures_delta.clear();
            out
        };
        // 一个 spinner 会画成一条 ≥ 8 个折点、线宽 3px 的弧线；页头里不该再出现它。
        let has_spinner = |out: &egui::FullOutput| -> bool {
            let mut spinner = false;
            for cs in &out.shapes {
                walk_shapes(&cs.shape, &mut |s| {
                    if let egui::epaint::Shape::Path(p) = s
                        && p.points.len() >= 8
                        && p.stroke.width >= 2.9
                    {
                        spinner = true;
                    }
                });
            }
            spinner
        };
        let text_color = |out: &egui::FullOutput, needle: &str| -> Option<egui::Color32> {
            let mut found = None;
            for cs in &out.shapes {
                walk_shapes(&cs.shape, &mut |s| {
                    if let egui::epaint::Shape::Text(t) = s
                        && t.galley.text().contains(needle)
                    {
                        found = t.galley.job.sections.first().map(|sec| sec.format.color);
                    }
                });
            }
            found
        };

        // 1) 进行中（检查 / 更新两个阶段）：页头没有内联转圈，也没有「正在检查更新…」「正在更新…」文案。
        state.update_busy = Some("正在检查更新…".to_string());
        state.update_notice = None;
        let out = draw(&mut state);
        assert!(
            find_text(&out.shapes, "正在检查更新").is_empty(),
            "检查进行中页头不该再画「正在检查更新…」：{:?}",
            find_text(&out.shapes, "正在检查更新")
        );
        assert!(!has_spinner(&out), "检查进行中页头不该再画内联转圈");
        let buttons: Vec<(String, egui::Rect)> = ["打开文件夹", "检查更新", "下载模组"]
            .iter()
            .map(|name| {
                let found = find_text(&out.shapes, name);
                assert_eq!(found.len(), 1, "页头按钮「{name}」应照常画出：{found:?}");
                (name.to_string(), found[0])
            })
            .collect();
        let rightmost = buttons.iter().map(|(_, r)| r.right()).fold(0.0_f32, f32::max);
        assert!(
            rightmost > 690.0 && rightmost <= 720.0,
            "右侧按钮应仍靠右对齐（最右文字右沿 {rightmost}，内容宽 720）"
        );

        state.update_busy = Some("正在更新 2 个模组…".to_string());
        let out = draw(&mut state);
        assert!(find_text(&out.shapes, "正在更新").is_empty(), "更新进行中页头不该再画内联文字");
        assert!(find_text(&out.shapes, "正在检查更新").is_empty());
        assert!(!has_spinner(&out), "更新进行中页头不该再画内联转圈");
        for (name, before) in &buttons {
            let again = find_text(&out.shapes, name);
            assert_eq!(again.len(), 1, "按钮「{name}」应照常画出");
            assert!(
                (again[0].min - before.min).length() < 0.01,
                "去掉内联提示后按钮「{name}」位置不该变：{:?} vs {:?}",
                again[0],
                before
            );
        }
        // `update_busy` 字段本身保留：进行中时「检查更新 / 全部更新」的可用性仍由它把关。
        assert!(state.update_busy.is_some());

        // 2) 空闲：没有进度文案、没有转圈，也没有结果提示。
        state.update_busy = None;
        state.update_notice = None;
        let out = draw(&mut state);
        assert!(find_text(&out.shapes, "正在检查更新").is_empty());
        assert!(find_text(&out.shapes, "检查完成").is_empty());
        assert!(!has_spinner(&out));

        // 3) 结果 / 取消 / 失败提示照常显示（成功用 accent_strong，失败用 DANGER），且不画转圈。
        state.update_notice = Some(("检查完成：模组均为最新版本".to_string(), true));
        let out = draw(&mut state);
        assert_eq!(
            find_text(&out.shapes, "检查完成：模组均为最新版本").len(),
            1,
            "成功提示应照常显示"
        );
        assert_eq!(
            text_color(&out, "检查完成：模组均为最新版本"),
            Some(theme::accent_strong()),
            "成功提示应仍用 accent_strong"
        );
        assert!(!has_spinner(&out));
        state.update_notice = Some(("已取消检查更新".to_string(), true));
        let out = draw(&mut state);
        assert_eq!(find_text(&out.shapes, "已取消检查更新").len(), 1, "取消提示应照常显示");
        assert_eq!(
            text_color(&out, "已取消检查更新"),
            Some(theme::accent_strong()),
            "取消提示应为中性强调色，不是失败红"
        );
        state.update_notice = Some(("已更新 1 个模组，1 个失败（详见日志）".to_string(), false));
        let out = draw(&mut state);
        assert_eq!(find_text(&out.shapes, "已更新 1 个模组").len(), 1, "失败提示应照常显示");
        assert_eq!(
            text_color(&out, "已更新 1 个模组"),
            Some(theme::DANGER),
            "失败提示应仍用 DANGER"
        );
        assert!(!has_spinner(&out));
    }

    #[test]
    fn the_pick_table_names_a_mod_the_same_way_the_list_does() {
        // 有译名就写「中文名（英文名）」，没有就只写英文名 —— 跟列表第一行
        // 一个写法，玩家在两处看到的得是同一个东西。
        let known = Check {
            path: PathBuf::from("m/sodium.jar"),
            filename: "sodium-fabric-0.6.13.jar".to_string(),
            title: Some("Sodium".to_string()),
            slug: Some("sodium".to_string()),
            current: Some("0.6.9".to_string()),
            latest: None,
            available: true,
        };
        let rows = update_rows(&[known]);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].1.contains("Sodium"), "{}", rows[0].1);
        assert_eq!(rows[0].2, "0.6.9 → 最新版本");
        assert_eq!(rows[0].3, "sodium-fabric-0.6.13.jar");
    }

    #[test]
    fn the_same_jar_is_listed_once_even_if_it_was_checked_twice() {
        // 扫两遍（或者手滑点了两次检查）会给出两条同路径的记录；表里只能有一行，
        // 否则勾一次更新两遍，第二遍去装一个刚被删掉的旧文件。
        let one = Check {
            path: PathBuf::from("m/a.jar"),
            filename: "a.jar".to_string(),
            title: Some("A".to_string()),
            slug: None,
            current: Some("1".to_string()),
            latest: None,
            available: true,
        };
        let rows = update_rows(&[one.clone(), one]);
        assert_eq!(rows.len(), 1);
    }
    #[test]
    fn a_checked_mod_keeps_its_own_update() {
        let mut state = State {
            version: "t".to_string(),
            mc_version: "1.21.1".to_string(),
            official_id: "t".to_string(),
            section: Section::Mods,
            version_path: PathBuf::from("v"),
            root: PathBuf::from("r"),
            shared: false,
            mods: Vec::new(),
            mod_titles: Default::default(),
            slug_asks: Default::default(),
            packs: Vec::new(),
            shaderpacks: Vec::new(),
            has_shaderpacks: false,
            saves: Vec::new(),
            backups: Vec::new(),
            error: None,
            loader: None,
            loader_open: None,
            loader_versions: Vec::new(),
            loader_loading: false,
            loader_error: None,
            loader_for: None,
            pending_delete: None,
            missing_parent: None,
            updates: Vec::new(),
            update_busy: None,
            update_notice: None,
            verify_toast: None,
            update_pick: None,
            game: aicraft_core::instancecfg::InstanceConfig::default(),
            export: None,
            exporting: None,
            export_notice: None,
            change_game: None,
            upgrade: None,
            mod_info: None,
            info_ask: None,
            info_pending: None,
            info_rect: None,
            info_scrolled: false,
            head_at: None,
            reveal_at: None,
            nav_enter: theme::NavTween::settled(NAV_SETTLED),
            from_home: false,
            more_open: false,
        };
        let old = PathBuf::from("r/mods/sodium-0.5.0.jar");
        state.set_updates(vec![
            Check {
                path: old.clone(),
                filename: "sodium-0.5.0.jar".to_string(),
                title: Some("Sodium".to_string()),
                slug: Some("sodium".to_string()),
                current: Some("0.5.0".to_string()),
                latest: Some(aicraft_core::modupdate::Latest {
                    version_number: "0.6.0".to_string(),
                    file: aicraft_core::modrinth::ModFile {
                        version_number: "0.6.0".to_string(),
                        url: "https://example.invalid/s.jar".to_string(),
                        filename: "sodium-0.6.0.jar".to_string(),
                        sha1: None,
                        size: None,
                    },
                }),
                available: true,
            },
            // 没新版的那条不该出现在结果里
            Check {
                path: PathBuf::from("r/mods/other.jar"),
                filename: "other.jar".to_string(),
                title: Some("Other".to_string()),
                slug: None,
                current: Some("1.0".to_string()),
                latest: None,
                available: true,
            },
        ]);
        assert_eq!(state.updates.len(), 1);
        assert!(state.update_busy.is_none());
        assert!(state.pending_update(&old).is_some());
        assert!(state
            .pending_update(Path::new("r/mods/other.jar"))
            .is_none());
    }

    #[test]
    fn a_pack_filename_drops_the_game_format_codes() {
        // 本机真有这么个包：作者把格式码写进了文件名，指望游戏渲染成彩色。
        assert_eq!(
            pack_label("!!!§l 立方构想 V4018 256x §r§0 2024-06-27 JAVA版 §r§0.zip"),
            "!!! 立方构想 V4018 256x 2024-06-27 JAVA版 .zip"
        );
        assert_eq!(pack_label("Sodium.zip"), "Sodium.zip", "没有格式码就原样");
        assert_eq!(pack_label("§r§0"), "§r§0", "剥完什么都不剩就退回原名");
    }

    #[test]
    fn every_section_asks_for_its_own_kind_of_icon() {
        // 四栏取图的来路全不一样：模组压在 jar 里、资源包是包里的 pack.png、
        // 光影包得按文件名去认、存档是游戏截的那张图。这条盯的是四个调用点
        // 各自传对了 Look，别一栏借了另一栏的取法。
        let source = include_str!("manage.rs");
        let mods = source.find("Section::Mods => {").expect("得有模组那一栏");
        let packs = source
            .find("Section::ResourcePacks => {")
            .expect("得有资源包那一栏");
        let shaders = source
            .find("Section::ShaderPacks => {")
            .expect("得有光影包那一栏");
        let saves = source.find("Section::Saves => {").expect("得有存档那一栏");
        assert!(&source[mods..packs].contains("Look::Mod"), "模组那一栏要用模组取法");
        assert!(
            &source[packs..shaders].contains("Look::Pack"),
            "资源包那一栏要用资源包取法"
        );
        assert!(
            &source[shaders..saves].contains("Look::Shader"),
            "光影包那一栏用它自己的打扮"
        );
        assert!(
            &source[saves..].contains("Look::Save"),
            "存档那一栏要读那张截图"
        );
    }

    #[test]
    fn the_backup_section_only_shows_up_when_there_are_backups() {
        let tmp = aicraft_core::testutil::fresh_dir("manage-backups");
        let vdir = tmp.join("versions").join("26.3");
        std::fs::create_dir_all(vdir.join("backups")).unwrap();
        std::fs::write(vdir.join("26.3.json"), r#"{"id":"26.3"}"#).unwrap();

        // 目录空着：这一栏不该出现在左边，也不该让人切进去。
        let mut state = State::new(&tmp, "26.3");
        assert!(state.backups.is_empty());
        assert!(!state.shows(Section::Backups));
        assert!(state.shows(Section::Saves), "别的栏一直都在");

        std::fs::write(vdir.join("backups").join("2024-06-06_world.zip"), b"zip").unwrap();
        state.section = Section::Backups;
        state.reload(&tmp);
        assert_eq!(state.backups.len(), 1);
        assert_eq!(state.count(Section::Backups), 1);
        assert!(state.shows(Section::Backups));

        // 备份删光之后，正停在备份栏的页面要退回加载器，而不是留个空壳。
        std::fs::remove_file(vdir.join("backups").join("2024-06-06_world.zip")).unwrap();
        state.reload(&tmp);
        assert_eq!(state.section, Section::Loader);
    }

    #[test]
    fn the_shader_section_waits_for_its_folder() {
        let tmp = aicraft_core::testutil::fresh_dir("manage-shaders");
        let vdir = tmp.join("versions").join("26.3");
        std::fs::create_dir_all(vdir.join("mods")).unwrap();
        std::fs::write(vdir.join("26.3.json"), r#"{"id":"26.3"}"#).unwrap();

        // 原版不建 shaderpacks/：没有这个目录就不该出现这一栏。
        let mut state = State::new(&tmp, "26.3");
        assert!(!state.has_shaderpacks);
        assert!(!state.shows(Section::ShaderPacks));
        assert!(state.shows(Section::ResourcePacks), "别的栏不受牵连");

        // 目录刚建出来、里头还空着：这时候就该出现，好让人点进去放东西。
        std::fs::create_dir_all(vdir.join("shaderpacks")).unwrap();
        state.reload(&tmp);
        assert!(state.shows(Section::ShaderPacks));
        assert_eq!(state.count(Section::ShaderPacks), 0);

        std::fs::write(vdir.join("shaderpacks").join("Bsl.zip"), b"zip").unwrap();
        state.section = Section::ShaderPacks;
        state.reload(&tmp);
        assert_eq!(state.count(Section::ShaderPacks), 1);
        assert_eq!(
            section_dir(&state, Section::ShaderPacks),
            vdir.join("shaderpacks")
        );

        // 目录被整个删掉之后，正停在这一栏的页面要退回概览，不留空壳。
        std::fs::remove_dir_all(vdir.join("shaderpacks")).unwrap();
        state.reload(&tmp);
        assert!(!state.shows(Section::ShaderPacks));
        assert_eq!(state.section, Section::Loader);
    }

    #[test]
    fn backups_live_in_the_instance_folder_even_when_shared() {
        // 共享模式下模组/资源包/存档都在 .minecraft 根目录，备份却跟着实例走：
        // 游戏自己就是把它写在 versions/<实例>/backups 的。
        let tmp = aicraft_core::testutil::fresh_dir("manage-backups-shared");
        let vdir = tmp.join("versions").join("26.3");
        std::fs::create_dir_all(vdir.join("backups")).unwrap();
        std::fs::write(vdir.join("26.3.json"), r#"{"id":"26.3"}"#).unwrap();
        std::fs::write(vdir.join("backups").join("a.zip"), b"zip").unwrap();

        let state = State::new(&tmp, "26.3");
        assert!(state.shared, "没有清单的版本按共享处理");
        assert_eq!(state.backups.len(), 1);
        assert_eq!(
            section_dir(&state, Section::Backups),
            vdir.join("backups")
        );
    }

    #[test]
    fn the_newest_loader_version_is_picked_when_the_list_arrives() {
        // 列表不再有「最新稳定版」那一行，默认值就得自己落到第一项上：
        // 一列版本摆着、一个都没选中，看着像是哪一步漏了。
        let tmp = aicraft_core::testutil::fresh_dir("manage-loader-autopick");
        std::fs::create_dir_all(tmp.join("versions").join("26.3")).unwrap();
        std::fs::write(tmp.join("versions").join("26.3").join("26.3.json"), r#"{"id":"26.3"}"#)
            .unwrap();
        let mut state = State::new(&tmp, "26.3");
        let mut draft = UpgradeDraft::new();
        draft.kind = Some(aicraft_core::loader::LoaderKind::Fabric);
        draft.target = "1.21.1".to_string();
        state.upgrade = Some(draft);

        state.set_upgrade_versions(
            aicraft_core::loader::LoaderKind::Fabric,
            "1.21.1".to_string(),
            vec![
                aicraft_core::loader::LoaderVersion {
                    version: "0.16.10".to_string(),
                    game_version: "1.21.1".to_string(),
                    stable: true,
                },
                aicraft_core::loader::LoaderVersion {
                    version: "0.15.11".to_string(),
                    game_version: "1.21.1".to_string(),
                    stable: true,
                },
            ],
        );

        let draft = state.upgrade.as_ref().unwrap();
        assert_eq!(draft.loader_version, "0.16.10");
        assert_eq!(draft.versions.len(), 2);
    }

    #[test]
    fn changing_the_target_version_drops_the_loader_list() {
        // 换游戏版本之后，上一份加载器清单对新版本不作数 —— 留着就会
        // 让玩家选一个在新版本上根本不存在的版本号。
        let mut draft = UpgradeDraft::new();
        draft.versions = vec![aicraft_core::loader::LoaderVersion {
            version: "0.16.10".to_string(),
            game_version: "1.21.1".to_string(),
            stable: true,
        }];
        draft.loader_version = "0.16.10".to_string();
        draft.listed_for = Some((Some(aicraft_core::loader::LoaderKind::Fabric), "1.21.1".to_string()));
        draft.loading = true;
        draft.version_error = Some("失败了".to_string());

        draft.reset_loader_versions();

        assert!(draft.versions.is_empty());
        assert!(draft.loader_version.is_empty());
        assert!(draft.listed_for.is_none());
        assert!(!draft.loading);
        assert!(draft.version_error.is_none());
    }
    #[test]
    fn reload_sees_new_files() {
        let tmp = aicraft_core::testutil::fresh_dir("manage-reload");
        let vdir = tmp.join("versions").join("26.3");
        std::fs::create_dir_all(vdir.join("resourcepacks")).unwrap();
        std::fs::write(vdir.join("26.3.json"), r#"{"id":"26.3"}"#).unwrap();
        std::fs::write(vdir.join("26.3.jar"), b"x").unwrap();

        let mut state = State::new(&tmp, "26.3");
        assert_eq!(state.packs.len(), 0);
        std::fs::write(vdir.join("resourcepacks").join("清爽.zip"), b"zz").unwrap();
        state.reload(&tmp);
        assert_eq!(state.packs.len(), 1);
    }

    #[test]
    fn a_mod_jar_that_cannot_be_read_still_gets_a_title() {
        // 占位 jar（空文件、坏包）读不出元数据：这时第一行退回文件名，
        // 而不是留一片空白 —— 玩家至少还看得出是哪个模组。
        let tmp = aicraft_core::testutil::fresh_dir("manage-mod-titles");
        let vdir = tmp.join("versions").join("26.3");
        std::fs::create_dir_all(vdir.join("mods")).unwrap();
        std::fs::write(vdir.join("26.3.json"), r#"{"id":"26.3"}"#).unwrap();
        std::fs::write(vdir.join("26.3.jar"), b"x").unwrap();
        std::fs::write(
            vdir.join("mods").join("sodium-fabric-0.5.0.jar"),
            b"not a zip",
        )
        .unwrap();
        std::fs::write(vdir.join("mods").join("lithium.jar.disabled"), b"").unwrap();

        let state = State::new(&tmp, "26.3");
        assert_eq!(state.mods.len(), 2);
        assert_eq!(
            state
                .mod_titles
                .get(&vdir.join("mods").join("sodium-fabric-0.5.0.jar"))
                .map(String::as_str),
            Some("sodium-fabric-0.5.0")
        );
        // 停用的那份也一样：`.disabled` 是我们加的，不属于它的名字。
        // 它恰好是个空文件，可 jar 名 `lithium` 撞上了表里的 `Lithium`，
        // 于是第一行还是拿到了译名 —— 比只写文件名又好一点。
        assert_eq!(
            state
                .mod_titles
                .get(&vdir.join("mods").join("lithium.jar.disabled"))
                .map(String::as_str),
            Some("锂（lithium）")
        );
    }

    #[test]
    fn reload_drops_the_titles_of_mods_that_are_gone() {
        let tmp = aicraft_core::testutil::fresh_dir("manage-mod-titles-gone");
        let vdir = tmp.join("versions").join("26.3");
        std::fs::create_dir_all(vdir.join("mods")).unwrap();
        std::fs::write(vdir.join("26.3.json"), r#"{"id":"26.3"}"#).unwrap();
        std::fs::write(vdir.join("mods").join("sodium.jar"), b"").unwrap();

        let mut state = State::new(&tmp, "26.3");
        assert_eq!(state.mod_titles.len(), 1);

        std::fs::remove_file(vdir.join("mods").join("sodium.jar")).unwrap();
        state.reload(&tmp);
        assert!(state.mods.is_empty());
        // 名字表跟着列表走：留下的条目会让画面上多出一行已经不存在的模组。
        assert!(state.mod_titles.is_empty());
    }

    fn a_loose_item(tmp: &Path, name: &str) -> Item {
        let mods = tmp.join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        let path = mods.join(name);
        std::fs::write(&path, b"").unwrap();
        Item {
            name: name.to_string(),
            path,
            bytes: 0,
            modified: None,
            is_dir: false,
        }
    }

    /// 把一份 `fabric.mod.json` 塞进一个真 jar 里，放在 `mods/` 下。
    fn a_jar_declaring(tmp: &Path, name: &str, manifest: &str) -> Item {
        let mods = tmp.join("mods");
        std::fs::create_dir_all(&mods).unwrap();
        let path = mods.join(name);
        let bytes = aicraft_core::testutil::make_zip(&[("fabric.mod.json", manifest.as_bytes())]);
        std::fs::write(&path, &bytes).unwrap();
        Item {
            name: name.to_string(),
            path,
            bytes: bytes.len() as u64,
            modified: None,
            is_dir: false,
        }
    }

    #[test]
    fn a_hostile_mod_id_never_becomes_a_modrinth_link() {
        // jar 里的 `id` 是作者随便写的，而拼出来的地址要交给 explorer.exe。
        // 带空格、斜杠、问号、引号、中文的一律锁着，不许拼进网址。
        let tmp = aicraft_core::testutil::fresh_dir("manage-links-hostile-id");
        for (index, id) in [
            "a b",
            "a/b",
            "a?x=1",
            "a\\\"b",
            "钠",
            "../escape",
        ]
        .iter()
        .enumerate()
        {
            let manifest = format!(r#"{{"id":"{}","name":"X"}}"#, id);
            let item = a_jar_declaring(&tmp, &format!("n{}.jar", index), &manifest);
            let links = mod_links(&item);
            assert!(
                links.modrinth.is_none(),
                "{} 不该拼出地址：{:?}",
                id,
                links.modrinth
            );
        }
        // 正常的那几个照样有
        let ok = a_jar_declaring(&tmp, "good.jar", r#"{"id":"fabric-api","name":"X"}"#);
        assert_eq!(
            mod_links(&ok).modrinth.as_deref(),
            Some("https://modrinth.com/mod/fabric-api")
        );
    }

    #[test]
    fn a_lookalike_github_host_never_becomes_a_github_link() {
        // `contact.sources` 同理：只有真的指向 github.com 的才算数。
        let tmp = aicraft_core::testutil::fresh_dir("manage-links-lookalike-host");
        for (index, url) in [
            "https://github.company.com/x/y",
            "https://github.com.evil.com/a/b",
            "https://notgithub.com/a/b",
        ]
        .iter()
        .enumerate()
        {
            let manifest = format!(
                r#"{{"id":"m{}","name":"X","contact":{{"sources":"{}"}}}}"#,
                index, url
            );
            let item = a_jar_declaring(&tmp, &format!("h{}.jar", index), &manifest);
            assert!(
                mod_links(&item).github.is_none(),
                "{} 不该被当成 GitHub 仓库",
                url
            );
        }
        let ok = a_jar_declaring(
            &tmp,
            "real.jar",
            r#"{"id":"real","name":"X","contact":{"sources":"https://github.com/owner/repo"}}"#,
        );
        assert_eq!(
            mod_links(&ok).github.as_deref(),
            Some("https://github.com/owner/repo")
        );
    }

    #[test]
    fn a_mod_without_any_manifest_keeps_its_links_locked() {
        // 空文件当 jar 读不出清单，slug 也没有 —— Modrinth 和 GitHub 两条
        // 都该锁着，不能凭文件名硬拼一个地址把玩家送去 404。
        let tmp = aicraft_core::testutil::fresh_dir("manage-mod-links-locked");
        let item = a_loose_item(&tmp, "something-nobody-knows.jar");
        let links = mod_links(&item);
        assert!(links.modrinth.is_none());
        assert!(links.github.is_none());
    }

    #[test]
    fn a_recognised_jar_links_to_the_slug_not_the_guessed_id() {
        // asa 那份 jar 的 id 拼出来是个软 404（HTTP 200 的「Project not found」）。
        // 后台按指纹认出来之后，气泡该指向真页面。
        let tmp = aicraft_core::testutil::fresh_dir("manage-links-resolved");
        let item = a_jar_declaring(&tmp, "asa.jar", r#"{"id":"asa","name":"X"}"#);
        assert_eq!(
            mod_links(&item).modrinth.as_deref(),
            Some("https://modrinth.com/mod/asa")
        );
        remember_projects(vec![(
            item.path.clone(),
            aicraft_core::modslug::Project {
                id: "Q9lVw8oc".to_string(),
                slug: "antideath-survival-assistant".to_string(),
                title: "AntiDeath-Survival-Assistant".to_string(),
            },
        )]);
        assert_eq!(
            mod_links(&item).modrinth.as_deref(),
            Some("https://modrinth.com/mod/antideath-survival-assistant")
        );
    }

    #[test]
    fn a_jar_that_modrinth_does_not_know_keeps_its_link_locked() {
        // 自己编译的、改过的、别处下的都不会出现在 Modrinth 上。问过之后
        // 就该锁着 —— 按 id 硬拼出来的页面同样是「找不到」，还不如别给。
        let tmp = aicraft_core::testutil::fresh_dir("manage-links-unknown");
        let item = a_jar_declaring(&tmp, "homemade.jar", r#"{"id":"homemade","name":"X"}"#);
        assert!(mod_links(&item).modrinth.is_some());
        remember_asked(&[ask_of(&item)]);
        assert!(mod_links(&item).modrinth.is_none());
    }

    #[test]
    fn a_changed_jar_is_asked_about_again() {
        // 「问过了」记的是路径 + 大小 + 修改时间：玩家换了一份新版本，
        // 大小变了，就得重新问一次，不能拿上一次的「没有」把它按死。
        let tmp = aicraft_core::testutil::fresh_dir("manage-links-asked-again");
        let item = a_jar_declaring(&tmp, "swap.jar", r#"{"id":"swap","name":"X"}"#);
        remember_asked(&[ask_of(&item)]);
        let mut bigger = item.clone();
        bigger.bytes += 1;
        assert!(mod_links(&bigger).modrinth.is_some());
    }

    #[test]
    fn an_open_bubble_turns_into_the_real_page_when_the_answer_lands() {
        // 气泡开着的时候后台才认出来：不用等玩家点第二下，同一个气泡就该换成真地址。
        let tmp = aicraft_core::testutil::fresh_dir("manage-links-late-answer");
        let vdir = tmp.join("versions").join("26.3");
        std::fs::create_dir_all(vdir.join("mods")).unwrap();
        std::fs::write(vdir.join("26.3.json"), r#"{"id":"26.3"}"#).unwrap();
        let item = a_jar_declaring(&vdir, "asa.jar", r#"{"id":"asa","name":"X"}"#);
        let mut state = State::new(&tmp, "26.3");
        assert_eq!(state.mods.len(), 1);
        let at = egui::pos2(10.0, 10.0);
        let card = egui::Rect::from_min_size(at, egui::vec2(4.0, 4.0));
        state.mod_info = Some(ModInfo::about(&item, "X".to_string(), card, at));
        assert_eq!(
            state.mod_info.as_ref().unwrap().links.modrinth.as_deref(),
            Some("https://modrinth.com/mod/asa")
        );
        remember_projects(vec![(
            item.path.clone(),
            aicraft_core::modslug::Project {
                id: "Q9lVw8oc".to_string(),
                slug: "antideath-survival-assistant".to_string(),
                title: "AntiDeath-Survival-Assistant".to_string(),
            },
        )]);
        state.refresh_mod_links();
        assert_eq!(
            state.mod_info.as_ref().unwrap().links.modrinth.as_deref(),
            Some("https://modrinth.com/mod/antideath-survival-assistant")
        );
    }

    #[test]
    fn an_open_bubble_locks_its_link_when_modrinth_says_it_has_none() {
        // 反过来的那一半：气泡先开、指纹后算完，答案却是「Modrinth 上没有」。
        // 这时不该继续挂着按 id 猜出来的那条地址 —— 玩家点进去就是个 404。
        let tmp = aicraft_core::testutil::fresh_dir("manage-links-late-lock");
        let vdir = tmp.join("versions").join("26.3");
        std::fs::create_dir_all(vdir.join("mods")).unwrap();
        std::fs::write(vdir.join("26.3.json"), r#"{"id":"26.3"}"#).unwrap();
        a_jar_declaring(&vdir, "homemade.jar", r#"{"id":"homemade","name":"X"}"#);
        let mut state = State::new(&tmp, "26.3");
        // 用列表里那一份：它的 `modified` 是盘上真读出来的，人工造的那份是 None，
        // 「问过没有」记的正是三元组，拿错一份就永远对不上。
        let item = state.mods[0].clone();
        let at = egui::pos2(10.0, 10.0);
        let card = egui::Rect::from_min_size(at, egui::vec2(4.0, 4.0));
        state.mod_info = Some(ModInfo::about(&item, "X".to_string(), card, at));
        assert!(state.mod_info.as_ref().unwrap().links.modrinth.is_some());
        remember_asked(&[ask_of(&item)]);
        state.refresh_mod_links();
        assert!(state.mod_info.as_ref().unwrap().links.modrinth.is_none());
    }

    #[test]
    fn the_mod_list_is_sorted_by_name() {
        // 模组那一页按名字排，不按修改时间：玩家找的是「那个模组」，不是
        // 「最近动过的那个」。用的就是画在第一行的那串，大小写不计。
        let tmp = aicraft_core::testutil::fresh_dir("manage-mods-by-name");
        let vdir = tmp.join("versions").join("26.3");
        std::fs::create_dir_all(vdir.join("mods")).unwrap();
        std::fs::write(vdir.join("26.3.json"), r#"{"id":"26.3"}"#).unwrap();
        a_jar_declaring(&vdir, "zeta.jar", r#"{"id":"zeta-example","name":"Zeta Example"}"#);
        a_jar_declaring(&vdir, "alpha.jar", r#"{"id":"alpha-example","name":"alpha example"}"#);
        let state = State::new(&tmp, "26.3");
        let names: Vec<String> = state.mods.iter().map(|i| state.mod_name_of(i)).collect();
        assert_eq!(names.len(), 2);
        assert!(names[0].contains("alpha example"), "{:?}", names);
        assert!(names[1].contains("Zeta Example"), "{:?}", names);
    }

    #[test]
    fn a_page_with_mods_hands_them_to_the_background_once() {
        // 排队这一趟只发生一次：`main` 取走之后同一批不会再来一遍，
        // 否则每帧都在给后台塞同样的几百个 jar。
        let tmp = aicraft_core::testutil::fresh_dir("manage-links-queue");
        let vdir = tmp.join("versions").join("26.3");
        std::fs::create_dir_all(vdir.join("mods")).unwrap();
        std::fs::write(vdir.join("26.3.json"), r#"{"id":"26.3"}"#).unwrap();
        std::fs::write(vdir.join("mods").join("a.jar"), b"").unwrap();
        std::fs::write(vdir.join("mods").join("b.jar"), b"").unwrap();
        let mut state = State::new(&tmp, "26.3");
        assert_eq!(state.take_slug_asks().len(), 2);
        assert!(state.take_slug_asks().is_empty());
        // 重扫一遍也不该把它们重新排进来（还没问过，所以还会排）—— 但 `main`
        // 已经把这两个取走了，同一批再进来只说明磁盘上确实还没答案。
        state.reload(&tmp);
        assert_eq!(state.take_slug_asks().len(), 2);
    }

    #[test]
    fn a_new_bubble_remembers_the_row_it_belongs_to() {
        let tmp = aicraft_core::testutil::fresh_dir("manage-mod-info-row");
        let item = a_loose_item(&tmp, "sodium-fabric-0.5.0.jar");
        let row = egui::Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(300.0, 46.0));
        let at = egui::pos2(280.0, 43.0);
        let info = ModInfo::about(&item, "钠（Sodium）".to_string(), row, at);
        assert_eq!(info.file, "sodium-fabric-0.5.0.jar");
        assert_eq!(info.title, "钠（Sodium）");
        // 卡片的矩形要留着：糊底靠它把这一张露出来，位置错了就认不出是哪一个。
        assert_eq!(info.card, row);
        assert_eq!(info.at, at);
    }

    #[test]
    fn reloading_the_list_closes_the_bubble() {
        // 重扫之后那一行可能已经不在了，气泡还挂着就指着一个不存在的东西。
        let tmp = aicraft_core::testutil::fresh_dir("manage-mod-info-reload");
        let vdir = tmp.join("versions").join("26.3");
        std::fs::create_dir_all(vdir.join("mods")).unwrap();
        std::fs::write(vdir.join("26.3.json"), r#"{"id":"26.3"}"#).unwrap();
        let mut state = State::new(&tmp, "26.3");
        let item = a_loose_item(&tmp, "sodium-fabric-0.5.0.jar");
        let row = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(10.0, 10.0));
        state.mod_info = Some(ModInfo::about(&item, "x".to_string(), row, row.center()));
        // 排队等着滚进视野的那一份也一样：它指的还是旧列表里的路径。
        state.info_pending = Some(item.path.clone());

        state.reload(&tmp);

        assert!(state.mod_info.is_none());
        assert!(state.info_pending.is_none());
    }

    #[test]
    fn the_bubble_clears_the_whole_card_and_only_flips_when_it_must() {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1125.0, 775.0));
        let at = egui::pos2(280.0, 43.0);
        // 列表当中那一张：往下放得开，气泡从卡片下沿开始，不碰按钮。
        let card = egui::Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(300.0, 46.0));
        let pos = bubble_pos(card, at, 168.0, screen);
        assert_eq!(pos.y, card.bottom() + 8.0);
        // 最底下那一张：下面放不下，翻到卡片上头，仍然整张让开。
        let card = egui::Rect::from_min_size(egui::pos2(10.0, 700.0), egui::vec2(300.0, 46.0));
        let pos = bubble_pos(card, at, 168.0, screen);
        assert_eq!(pos.y, card.top() - 8.0 - 168.0);
        // 卡片自己就占满一屏：两头都放不开，还是往下，交给 constrain 兜。
        let card = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(300.0, 775.0));
        let pos = bubble_pos(card, at, 168.0, screen);
        assert_eq!(pos.y, card.bottom() + 8.0);
    }

    /// 糊底下面那层界面，气泡开着的时候必须按不动 —— 否则一点下去会同时
    /// 收起气泡、又顺手把底下的开关拨了。
    #[test]
    fn the_blurred_background_swallows_clicks() {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0));
        let target = egui::Rect::from_min_size(egui::pos2(10.0, 10.0), egui::vec2(80.0, 24.0));

        fn frame(
            ctx: &egui::Context,
            blocked: bool,
            hits: &std::cell::Cell<usize>,
            target: egui::Rect,
            screen: egui::Rect,
            events: Vec<egui::Event>,
        ) {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| {
                    if ui.put(target, egui::Button::new("底下的按钮")).clicked() {
                        hits.set(hits.get() + 1);
                    }
                    if blocked {
                        block_clicks(ctx, screen);
                    }
                },
            );
            out.textures_delta.clear();
        }

        fn frames(
            ctx: &egui::Context,
            blocked: bool,
            hits: &std::cell::Cell<usize>,
            target: egui::Rect,
            screen: egui::Rect,
        ) {
            let click = |pressed: bool| egui::Event::PointerButton {
                pos: target.center(),
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            // 第一帧空跑：egui 要先把这一层登记下来，命中判定从下一帧才认它。
            frame(ctx, blocked, hits, target, screen, Vec::new());
            frame(ctx, blocked, hits, target, screen, Vec::new());
            frame(ctx, blocked, hits, target, screen, vec![egui::Event::PointerMoved(target.center())]);
            frame(ctx, blocked, hits, target, screen, vec![click(true)]);
            frame(ctx, blocked, hits, target, screen, vec![click(false)]);
        }

        let hits = std::cell::Cell::new(0);
        let blocked = egui::Context::default();
        frames(&blocked, true, &hits, target, screen);
        assert_eq!(hits.get(), 0, "拦截层没把点击按住");

        // 没有拦截层时同一次点击必须打得着，否则是这段测试自己没点对位置。
        let open = egui::Context::default();
        frames(&open, false, &hits, target, screen);
        assert_eq!(hits.get(), 1, "拦截层不在时点击应当照常生效");
    }

    /// 一帧里真正看得见的顶点数：把图形走一遍真实的网格化，只数 alpha 不为零的顶点。
    ///
    /// 不能只数 shape 的个数：透明度归零的卡片底、投影和字仍然会留在列表里，
    /// 只是每个顶点都是全透明、屏幕上看不见。
    fn painted_nodes(ctx: &egui::Context, shapes: Vec<egui::epaint::ClippedShape>) -> usize {
        ctx.tessellate(shapes, 1.0)
            .into_iter()
            .map(|clipped| match clipped.primitive {
                egui::epaint::Primitive::Mesh(mesh) => {
                    mesh.vertices.iter().filter(|v| v.color.a() > 0).count()
                }
                _ => 0,
            })
            .sum()
    }

    /// 概览页：页头落完以后，卡片也按队列浮上来，不再原地直接砸在眼前。
    #[test]
    fn the_overview_cards_reveal_in_turn() {
        let tmp = aicraft_core::testutil::fresh_dir("manage-reveal-overview");
        let vdir = tmp.join("versions").join("26.3");
        std::fs::create_dir_all(&vdir).unwrap();
        std::fs::write(vdir.join("26.3.json"), r#"{"id":"26.3"}"#).unwrap();
        let mut state = State::new(&tmp, "26.3");
        assert_eq!(state.section, Section::Loader);
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 700.0));
        let draw = |state: &mut State, reveal: Option<f32>| -> usize {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    ui.set_width(720.0);
                    loader_section(ui, state, &tmp, false, reveal);
                },
            );
            out.textures_delta.clear();
            painted_nodes(&ctx, out.shapes)
        };
        assert!(draw(&mut state, None) > 0, "动画关着时该照常画出整页");
        // 起步那一刻整页卡片（包括纯原版底部那句说明）都还是透明的：
        // 漏掉任何一张，这一帧就会多出它。
        assert_eq!(
            draw(&mut state, Some(0.0)),
            0,
            "概览页还有内容没走逐行进场，起步帧就露出来了"
        );
        // 过了第一张的排队时间，前面的卡片已经升上来一些。
        assert!(
            draw(&mut state, Some(0.15)) > 0,
            "进场途中应当已经有卡片浮出来"
        );
    }
    /// 调优开关那颗控件会占满 `available_width()`，在 horizontal 里若不先收窄，
    /// 右边那行中文会被挤出内容宽度 —— 曾经就是这样，玩家只看到一颗孤零零的开关，
    /// 而轨道左边还写着英文 id。这条测试盯住两件事：画出来的文字里没有那串 id，
    /// 中文标签的右沿落在内容宽度以内（不是落在整个屏幕里 —— 被挤出去的标签
    /// 仍在屏幕内，只是越过了这一页的右边界，看起来像凭空消失）。
    #[test]
    fn the_tuning_switch_shows_its_chinese_label_inside_the_row() {
        const CONTENT_W: f32 = 720.0;
        let tmp = aicraft_core::testutil::fresh_dir("manage-tune-switch-layout");
        let vdir = tmp.join("versions").join("26.3");
        std::fs::create_dir_all(&vdir).unwrap();
        std::fs::write(vdir.join("26.3.json"), r#"{"id":"26.3"}"#).unwrap();
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 900.0));
        let settings = aicraft_core::settings::Settings::default();
        let mut java = crate::settings::JavaScan::default();
        let mut state = State::new(&tmp, "26.3");
        state.section = Section::Game;
        state.game.follow_global = false;

        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                ui.set_width(CONTENT_W);
                egui::ScrollArea::vertical()
                    .id_salt("manage-tune-switch-test")
                    .show(ui, |ui| {
                        game_section(ui, &mut state, &tmp, &settings, &mut java, false, None);
                    });
            },
        );

        let mut label_right: Option<f32> = None;
        let mut stray_id = false;
        for clipped in &out.shapes {
            let egui::Shape::Text(text) = &clipped.shape else {
                continue;
            };
            let content = text.galley.text();
            if content.contains("manage-") {
                stray_id = true;
            }
            if content == "自动优化 JVM 参数" {
                let painted = egui::Rect::from_min_size(
                    text.pos,
                    egui::vec2(text.galley.size().x, text.galley.size().y),
                );
                label_right = Some(painted.right());
            }
        }
        out.textures_delta.clear();

        assert!(!stray_id, "开关轨道左边不该出现英文 id");
        let right = label_right.expect("「自动优化 JVM 参数」没有画出来");
        assert!(
            right <= CONTENT_W,
            "标签右沿 {right} 越过了内容宽度 {CONTENT_W}，会被裁掉"
        );
    }

    /// 游戏设置：勾选框和下面的设置卡也走同一条进场时间轴。
    #[test]
    fn the_game_settings_reveal_in_turn() {
        let tmp = aicraft_core::testutil::fresh_dir("manage-reveal-game");
        let vdir = tmp.join("versions").join("26.3");
        std::fs::create_dir_all(&vdir).unwrap();
        std::fs::write(vdir.join("26.3.json"), r#"{"id":"26.3"}"#).unwrap();
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 700.0));
        let settings = aicraft_core::settings::Settings::default();
        let mut java = crate::settings::JavaScan::default();
        let mut state = State::new(&tmp, "26.3");
        state.section = Section::Game;
        let mut draw = |follow_global: bool, reveal: Option<f32>| -> usize {
            state.game.follow_global = follow_global;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    ui.set_width(720.0);
                    egui::ScrollArea::vertical()
                        .id_salt("manage-game-test")
                        .show(ui, |ui| {
                            game_section(ui, &mut state, &tmp, &settings, &mut java, false, reveal);
                        });
                },
            );
            out.textures_delta.clear();
            painted_nodes(&ctx, out.shapes)
        };
        for follow_global in [true, false] {
            assert!(
                draw(follow_global, None) > 0,
                "沿用全局 = {follow_global} 时该照常画出设置页"
            );
            assert_eq!(
                draw(follow_global, Some(0.0)),
                0,
                "沿用全局 = {follow_global} 时还有内容没走进场，起步帧就露出来了"
            );
            assert!(
                draw(follow_global, Some(0.15)) > 0,
                "沿用全局 = {follow_global} 时进场途中应当已有内容浮出来"
            );
        }
    }

    fn fresh_toast_dir(tag: &str) -> aicraft_core::testutil::TempDir {
        let tmp = aicraft_core::testutil::fresh_dir(tag);
        let vdir = tmp.join("versions").join("26.4");
        std::fs::create_dir_all(&vdir).unwrap();
        std::fs::write(vdir.join("26.4.json"), r#"{"id":"26.4"}"#).unwrap();
        tmp
    }

    fn walk_shapes(shape: &egui::epaint::Shape, visit: &mut impl FnMut(&egui::epaint::Shape)) {
        match shape {
            egui::epaint::Shape::Vec(v) => {
                for s in v {
                    walk_shapes(s, visit);
                }
            }
            other => visit(other),
        }
    }

    fn find_text(shapes: &[egui::epaint::ClippedShape], needle: &str) -> Vec<egui::Rect> {
        let mut found = Vec::new();
        for cs in shapes {
            walk_shapes(&cs.shape, &mut |s| {
                if let egui::epaint::Shape::Text(t) = s
                    && t.galley.text().contains(needle)
                {
                    found.push(egui::Rect::from_min_size(t.pos, t.galley.size()));
                }
            });
        }
        found
    }

    /// 包住 `at` 的那一圈提示底框（主题卡片底 + 主题描边）。
    fn toast_frames(shapes: &[egui::epaint::ClippedShape], at: egui::Pos2) -> Vec<egui::Rect> {
        let mut found = Vec::new();
        for cs in shapes {
            walk_shapes(&cs.shape, &mut |s| {
                if let egui::epaint::Shape::Rect(r) = s
                    && r.fill == theme::card_fill()
                    && r.stroke.color == theme::BORDER
                    && r.rect.contains(at)
                {
                    found.push(r.rect);
                }
            });
        }
        found
    }

    #[test]
    fn verify_toast_frame_walks_through_enter_hold_and_fade() {
        assert!(
            (2.5..=4.0).contains(&VERIFY_TOAST_SECS),
            "提示总寿命应在 2.5–4 秒，实际 {}",
            VERIFY_TOAST_SECS
        );
        for gone in [-0.01, VERIFY_TOAST_SECS, VERIFY_TOAST_SECS + 1.0] {
            let frame = verify_toast_frame(gone, true);
            assert!(!frame.visible, "{gone} 秒时提示应当已经消失");
            assert_eq!(frame.alpha, 0.0);
        }
        // 入场：三次缓出，从下方 6px 外浮到位，同时由透明变实。
        let start = verify_toast_frame(0.0, true);
        assert!(start.visible);
        assert_eq!(start.alpha, 0.0);
        assert_eq!(start.rise, VERIFY_TOAST_RISE_PX);
        let early = verify_toast_frame(0.05, true);
        assert!(early.visible && early.alpha > 0.0 && early.alpha < 1.0);
        assert!(early.rise > 0.0 && early.rise < VERIFY_TOAST_RISE_PX);
        let mid_in = verify_toast_frame(VERIFY_TOAST_IN_SECS * 0.5, true);
        assert!((mid_in.alpha - 0.875).abs() < 1e-4, "入场到一半应已到 0.875，实际 {}", mid_in.alpha);
        assert!((mid_in.rise - VERIFY_TOAST_RISE_PX * 0.125).abs() < 1e-4);
        // 停留：全不透明、不再偏移。
        for at in [VERIFY_TOAST_IN_SECS, 1.0, VERIFY_TOAST_IN_SECS + VERIFY_TOAST_HOLD_SECS - 0.001] {
            let frame = verify_toast_frame(at, true);
            assert!(frame.visible, "{at} 秒时应在停留期");
            assert_eq!(frame.alpha, 1.0);
            assert_eq!(frame.rise, 0.0);
        }
        // 淡出：线性由实到虚，仍然留在最终位置。
        let mid_out = verify_toast_frame(VERIFY_TOAST_SECS - VERIFY_TOAST_OUT_SECS * 0.5, true);
        assert!(mid_out.visible);
        assert!((mid_out.alpha - 0.5).abs() < 1e-4, "淡出到一半应剩 0.5，实际 {}", mid_out.alpha);
        assert_eq!(mid_out.rise, 0.0);
        let almost = verify_toast_frame(VERIFY_TOAST_SECS - 0.001, true);
        assert!(almost.visible && almost.alpha > 0.0 && almost.alpha < 0.01);
    }

    #[test]
    fn verify_toast_without_animation_shows_at_once_and_still_expires() {
        for at in [0.0, 0.05, VERIFY_TOAST_IN_SECS * 0.5, 1.0, VERIFY_TOAST_SECS - 0.001] {
            let frame = verify_toast_frame(at, false);
            assert!(frame.visible, "{at} 秒时应直接显示");
            assert_eq!(frame.alpha, 1.0, "关动画时不该有淡入，{at} 秒即全可见");
            assert_eq!(frame.rise, 0.0, "关动画时不该有上浮");
        }
        for at in [-0.01, VERIFY_TOAST_SECS, VERIFY_TOAST_SECS + 1.0] {
            let frame = verify_toast_frame(at, false);
            assert!(!frame.visible, "{at} 秒时应照常到期消失");
            assert_eq!(frame.alpha, 0.0);
        }
    }

    #[test]
    fn a_clean_verify_raises_the_toast_and_a_new_one_restarts_its_clock() {
        let tmp = fresh_toast_dir("manage-toast-state");
        let mut state = State::new(&tmp, "26.4");
        assert!(!state.notice_verified("26.5", 0), "别份实例的结果不该在眼前这份实例上弹提示");
        assert!(state.verify_toast.is_none());
        assert!(state.notice_verified("26.4", 0));
        let mut first = state.verify_toast.expect("成功校验后应有提示");
        assert_eq!(first.started, None, "起点应在第一次绘制时才钉住");
        assert_eq!(first.elapsed(10.0), 0.0);
        assert!((first.elapsed(12.5) - 2.5).abs() < 1e-4);
        assert!(verify_toast_frame(first.elapsed(12.99), true).visible);
        // 12.5 秒时又校验成功：整块换新，旧计时（10.0 + 3.0 = 13.0 截止）作废。
        assert!(state.notice_verified("26.4", 0));
        let mut second = state.verify_toast.expect("再次成功应换上新提示");
        assert_eq!(second.started, None);
        assert_eq!(second.elapsed(13.05), 0.0, "新提示该从它第一次绘制的时刻重新计时");
        let frame = verify_toast_frame(second.elapsed(14.0), true);
        assert!(frame.visible && frame.alpha == 1.0, "旧的截止时间不该关掉新提示");
        assert!(!verify_toast_frame(first.elapsed(13.5), true).visible);
        // 发现问题的结果让同一实例上还没消失的成功提示立刻收掉；别份实例的失败不动它。
        assert!(!state.notice_verified("26.5", 1));
        assert!(state.verify_toast.is_some());
        assert!(!state.notice_verified("26.4", 2));
        assert!(state.verify_toast.is_none(), "失败时不该还挂着「资源完整」的提示");
    }

    #[test]
    fn the_verify_toast_sits_above_the_overview_cards_and_clears_when_it_expires() {
        let tmp = fresh_toast_dir("manage-toast-render");
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1125.0, 775.0));
        let settings = aicraft_core::settings::Settings::default();
        assert!(settings.animate_ui, "默认应开着界面动画");
        let mut state = State::new(&tmp, "26.4");
        state.head_at = None;
        state.reveal_at = None;
        state.nav_enter = theme::NavTween::settled(NAV_SETTLED);
        state.verify_toast = Some(VerifyToast::new());
        let mut java = crate::settings::JavaScan::default();
        let mut icons = crate::icons::Cache::default();

        let mut render = |state: &mut State, now: f64| -> egui::FullOutput {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(now),
                    ..Default::default()
                },
                |ui| {
                    // 真实窗口顶上那条 38px 标题栏；管理页从它下面开始。
                    egui::Panel::top("verify-toast-titlebar").exact_size(38.0).show(ui, |_ui| {});
                    page(ui, state, &tmp, &settings, &mut java, &mut icons, &[], false, false);
                },
            );
            out.textures_delta.clear();
            out
        };

        // 第一帧是 Area 的 sizing pass，不出图形；第二帧（elapsed = 1.0，停留期）才画。
        let _warmup = render(&mut state, 10.0);
        let out = render(&mut state, 11.0);
        let texts = find_text(&out.shapes, VERIFY_TOAST_TEXT);
        assert_eq!(texts.len(), 1, "停留期应画出且只画一次「{VERIFY_TOAST_TEXT}」");
        let frames = toast_frames(&out.shapes, texts[0].center());
        assert_eq!(frames.len(), 1, "提示文字应包在一圈主题底框里");
        let frame = frames[0];
        let center = frame.center();
        // 1125×775 逻辑画布 + 38px 标题栏：内容区中线 651.5、让 50 → 601.5；
        // 顶沿 38 + 15 = 53，框高 38，几何中心在 72。
        assert!((center.x - 601.5).abs() <= 1.0, "提示横向没落到内容区标题右侧：{center:?}");
        assert!((center.y - 72.0).abs() <= 1.0, "提示纵向没落在页头那一行：{center:?}");
        let asked = egui::pos2(601.0, 94.0);
        let distance = ((center.x - asked.x).powi(2) + (center.y - asked.y).powi(2)).sqrt();
        assert!(distance <= 30.0, "提示中心距玩家红框中心 {distance:.1}px，超出 ±30px");
        assert!(
            frame.min.x >= screen.min.x
                && frame.max.x <= screen.max.x
                && frame.min.y >= screen.min.y
                && frame.max.y <= screen.max.y,
            "提示框 {frame:?} 超出窗口 {screen:?}"
        );
        let title = find_text(&out.shapes, "概览")
            .into_iter()
            .find(|r| r.left() >= 190.0)
            .expect("右侧内容区的「概览」标题应当画出来");
        assert!(!frame.intersects(title), "提示框 {frame:?} 压到了「概览」标题 {title:?}");
        assert!(
            (center.y - title.center().y).abs() <= 15.0,
            "提示应与「概览」标题在同一水平行：提示中心 {}，标题中线 {}",
            center.y,
            title.center().y
        );
        // 第一张概览卡片（宽卡片）的顶沿应当在提示框底沿之下。
        let mut first_card_top = f32::INFINITY;
        for cs in &out.shapes {
            walk_shapes(&cs.shape, &mut |s| {
                if let egui::epaint::Shape::Rect(r) = s
                    && r.fill == theme::card_fill()
                    && r.rect.width() > 400.0
                    && r.rect.top() > title.bottom()
                {
                    first_card_top = first_card_top.min(r.rect.top());
                }
            });
        }
        assert!(first_card_top.is_finite(), "概览页第一张卡片应当画出来");
        assert!(
            frame.bottom() <= first_card_top,
            "提示框底沿 {} 压到了第一张卡片顶沿 {first_card_top}",
            frame.bottom()
        );
        assert_eq!(state.verify_toast.and_then(|t| t.started), Some(10.0));

        // 换到别的分栏：提示不挪位置，计时也不重来。
        state.section = Section::Mods;
        let out = render(&mut state, 11.5);
        let texts = find_text(&out.shapes, VERIFY_TOAST_TEXT);
        assert_eq!(texts.len(), 1, "切到模组列表后提示仍应在");
        let moved = toast_frames(&out.shapes, texts[0].center())[0];
        assert!(
            (moved.center() - center).length() <= 0.01,
            "换分栏把提示从 {frame:?} 挪到了 {moved:?}"
        );
        assert_eq!(state.verify_toast.and_then(|t| t.started), Some(10.0), "切分栏不该重置计时");

        // 过了 3 秒：状态清空，不再绘制文字或底框。
        let out = render(&mut state, 13.05);
        assert!(state.verify_toast.is_none(), "到期后应把提示状态清掉，不再建 Area");
        assert!(find_text(&out.shapes, VERIFY_TOAST_TEXT).is_empty(), "到期后不该再画提示文字");
        for cs in &out.shapes {
            walk_shapes(&cs.shape, &mut |s| {
                if let egui::epaint::Shape::Rect(r) = s {
                    assert!(
                        !(r.fill == theme::card_fill()
                            && r.stroke.color == theme::BORDER
                            && r.rect.width() > 100.0
                            && r.rect.width() < 400.0
                            && r.rect.contains(center)),
                        "到期后还残留着提示底框 {:?}",
                        r.rect
                    );
                }
            });
        }
    }

    #[test]
    fn the_verify_toast_skips_motion_when_animation_is_off_but_still_expires() {
        let tmp = fresh_toast_dir("manage-toast-no-anim");
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1125.0, 775.0));
        let settings = aicraft_core::settings::Settings { animate_ui: false, ..Default::default() };
        let mut state = State::new(&tmp, "26.4");
        state.head_at = None;
        state.reveal_at = None;
        state.nav_enter = theme::NavTween::settled(NAV_SETTLED);
        state.verify_toast = Some(VerifyToast::new());
        let mut java = crate::settings::JavaScan::default();
        let mut icons = crate::icons::Cache::default();

        let mut render = |state: &mut State, now: f64| -> egui::FullOutput {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(now),
                    ..Default::default()
                },
                |ui| {
                    egui::Panel::top("verify-toast-no-anim-titlebar").exact_size(38.0).show(ui, |_ui| {});
                    page(ui, state, &tmp, &settings, &mut java, &mut icons, &[], false, false);
                },
            );
            out.textures_delta.clear();
            out
        };

        let _warmup = render(&mut state, 10.0);
        // elapsed = 0.05：开着动画时此刻还在淡入、上浮；关着动画应当第一帧就完全到位。
        let out = render(&mut state, 10.05);
        let texts = find_text(&out.shapes, VERIFY_TOAST_TEXT);
        assert_eq!(texts.len(), 1, "关动画时提示应直接显示");
        let frames = toast_frames(&out.shapes, texts[0].center());
        assert_eq!(frames.len(), 1);
        let frame = frames[0];
        assert!(
            (frame.center().x - 601.5).abs() <= 1.0 && (frame.center().y - 71.0).abs() <= 1.0,
            "关动画时不该上浮，中心应直接在 (601.5, 72)，实际 {:?}",
            frame.center()
        );
        // 把这一帧真实网格化：提示区域里应当已经有全不透明（alpha = 255）的顶点。
        let meshes = ctx.tessellate(out.shapes.clone(), 1.0);
        let brightest = meshes
            .iter()
            .filter_map(|clipped| match &clipped.primitive {
                egui::epaint::Primitive::Mesh(mesh) => Some(
                    mesh.vertices
                        .iter()
                        .filter(|v| {
                            v.pos.x > frame.min.x && v.pos.x < frame.max.x && v.pos.y > frame.min.y && v.pos.y < frame.max.y
                        })
                        .map(|v| v.color.a())
                        .max()
                        .unwrap_or(0),
                ),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        assert_eq!(brightest, 255, "关动画时第一帧就应完全不透明，实际最高 alpha {brightest}");
        assert_eq!(state.verify_toast.and_then(|t| t.started), Some(10.0));

        // 停留到接近 3 秒仍在（只是不播淡出），一到 3 秒就消失。
        let out = render(&mut state, 12.9);
        assert_eq!(find_text(&out.shapes, VERIFY_TOAST_TEXT).len(), 1, "关动画时也应到 3 秒才消失");
        let out = render(&mut state, 13.1);
        assert!(state.verify_toast.is_none(), "关动画时计时仍应到期清空");
        assert!(find_text(&out.shapes, VERIFY_TOAST_TEXT).is_empty(), "到期后不该还画着提示");
        assert!(toast_frames(&out.shapes, frame.center()).is_empty(), "到期后不该还残留提示底框");
    }

    #[test]
    fn the_verify_toast_lets_clicks_pass_through_to_the_widgets_below() {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1125.0, 775.0));
        let anchor = egui::Rect::from_min_max(egui::pos2(178.0, 38.0), egui::pos2(1125.0, 775.0));
        let mut toast = Some(VerifyToast::new());
        let mut hits = 0usize;
        let mut drawn = 0usize;
        let step = |toast: &mut Option<VerifyToast>, now: f64, events: Vec<egui::Event>, hits: &mut usize, drawn: &mut usize| -> egui::FullOutput {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(now),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let behind = ui.interact(screen, ui.make_persistent_id("verify-toast-behind"), egui::Sense::click());
                    if behind.clicked() {
                        *hits += 1;
                    }
                    if verify_toast(ui.ctx(), toast, anchor, true) {
                        *drawn += 1;
                    }
                },
            );
            out.textures_delta.clear();
            out
        };
        let _warmup = step(&mut toast, 10.0, Vec::new(), &mut hits, &mut drawn);
        // 到停留期（全不透明）再取提示框中心；第一帧仍是 sizing pass，不出图形。
        let out = step(&mut toast, 11.0, Vec::new(), &mut hits, &mut drawn);
        let texts = find_text(&out.shapes, VERIFY_TOAST_TEXT);
        assert_eq!(texts.len(), 1, "点击测试前提示应已画出来");
        let target = toast_frames(&out.shapes, texts[0].center())[0].center();
        let button = |pressed: bool| egui::Event::PointerButton {
            pos: target,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        step(&mut toast, 11.1, vec![egui::Event::PointerMoved(target)], &mut hits, &mut drawn);
        step(&mut toast, 11.2, vec![button(true)], &mut hits, &mut drawn);
        step(&mut toast, 11.3, vec![button(false)], &mut hits, &mut drawn);
        assert!(toast.is_some(), "这几次点击都发生在提示还没到期的时候");
        assert!(drawn >= 4, "点击期间提示应一直画着");
        assert!(hits >= 1, "点在提示框正中却打不着底下的控件：提示层拦住了输入");
    }

    #[test]
    fn the_verify_button_can_be_pressed_again_while_the_toast_is_showing() {
        let tmp = fresh_toast_dir("manage-toast-reclick");
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1125.0, 775.0));
        let settings = aicraft_core::settings::Settings::default();
        let mut state = State::new(&tmp, "26.4");
        state.head_at = None;
        state.reveal_at = None;
        state.nav_enter = theme::NavTween::settled(NAV_SETTLED);
        state.verify_toast = Some(VerifyToast::new());
        let mut java = crate::settings::JavaScan::default();
        let mut icons = crate::icons::Cache::default();
        let mut render = |state: &mut State, now: f64, events: Vec<egui::Event>| -> (egui::FullOutput, Option<Action>) {
            let mut action = None;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(now),
                    events,
                    ..Default::default()
                },
                |ui| {
                    egui::Panel::top("verify-toast-reclick-titlebar").exact_size(38.0).show(ui, |_ui| {});
                    action = page(ui, state, &tmp, &settings, &mut java, &mut icons, &[], false, false);
                },
            );
            out.textures_delta.clear();
            (out, action)
        };
        let _ = render(&mut state, 10.0, Vec::new());
        let (out, _) = render(&mut state, 10.1, Vec::new());
        assert_eq!(find_text(&out.shapes, VERIFY_TOAST_TEXT).len(), 1, "提示应当正在显示");
        let button = find_text(&out.shapes, "校验资源")
            .into_iter()
            .next()
            .expect("「校验资源」按钮应当画出来")
            .center();
        let press = |pressed: bool| egui::Event::PointerButton {
            pos: button,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let mut clicked = false;
        for (now, events) in [
            (10.2, vec![egui::Event::PointerMoved(button)]),
            (10.3, vec![press(true)]),
            (10.4, vec![press(false)]),
        ] {
            let (_, action) = render(&mut state, now, events);
            if matches!(action, Some(Action::VerifyResources)) {
                clicked = true;
            }
        }
        assert!(clicked, "提示显示期间再点「校验资源」应当照常触发校验");
        assert!(state.verify_toast.is_some(), "再点一下按钮不该把提示本身弄没");
    }
}
