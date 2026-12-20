//! 把一份已经装好的实例整体升级到更新的游戏版本。
//!
//! 版本升级要做四件事，顺序不能换：
//!
//! 1. 装新底座的**原版**（加载器那一层要 inheritsFrom 到它）；
//! 2. 把加载器装到新实例上 —— 加载器版本得换，旧的那份是按旧游戏版本编的；
//! 3. 把玩家数据（模组、配置、存档、选项）复制到新实例；
//! 4. 再把模组换成能在新底座上跑的最新版。
//!
//! 为什么复制成一份新实例，而不是就地升级：加载器与模组的兼容区间是跟着游戏
//! 版本走的，跨一个大版本之后旧实例大概率跑不起来。留一份原样的东西，玩家想
//! 回去随时能回去；就地升级是不可逆的，出问题只能重装。
//!
//! 分成 plan 与 execute 两半：plan 只读盘、只查网络，得到的计划够界面摊开讲
//! 清楚「要升到哪一版、加载器会换成什么、几个模组有新版本、要复制多少」；
//! 玩家点头之后 execute 才动盘。中途出错或取消时，新实例目录整个删掉，
//! 原实例一个字节都没碰过。
//!
//! 复制一律往新实例自己的目录里放（versions/<新实例>/saves 等），哪怕原实例是
//! 共享模式、数据躺在游戏根目录下也一样：新实例是隔离的，原实例那份不会被新版
//! 本的游戏改写掉。
//!
//! 带什么过去是逐条挑的：模组一个 jar 一条，存档一个世界一条，资源包、光影包
//! 同理，配置整目录一条。默认全带，玩家可以取消勾选 —— 所以这里没有「目录名
//! 清单」，而是用 [`candidates`] 摊成一张张可勾选的条目。
//!
//! 模组还有一件绕不开的事：跨大版本之后，一部分模组在新版本上根本没有能装的
//! 版本。硬带过去，新实例一启动就崩，而玩家看不出是哪一个的问题。所以认得出
//! 项目、但新底座上确实没有对应版本的模组**不带过去**，记进 [`ModGap`] 在报告
//! 里列出来；认不出的（自己编译、自己改过的）原样带过去，同样记一条 —— 那种
//! 情况没人能替他判断，如实说出来比替他决定好。

use std::path::{Path, PathBuf};

use crate::cancel::CancelToken;
use crate::install;
use crate::instance;
use crate::loader::{self, LoaderKind, LoaderProgress};
use crate::modrinth;
use crate::modupdate;
use crate::settings::Mirror;
use crate::speed::Budget;

/// 能带过去的一类东西。
///
/// 分组只为了让对话框分节排版，别的一概不管：复制的时候一条一条按路径走，
/// 与组无关。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyGroup {
    Mods,
    Worlds,
    Packs,
    Shaders,
    Config,
}

impl CopyGroup {
    /// 对话框里的排版顺序：先模组，再玩家最在意的存档，最后配置。
    pub const ALL: [CopyGroup; 5] = [
        CopyGroup::Mods,
        CopyGroup::Worlds,
        CopyGroup::Packs,
        CopyGroup::Shaders,
        CopyGroup::Config,
    ];

    pub fn label(self) -> &'static str {
        match self {
            CopyGroup::Mods => "模组",
            CopyGroup::Worlds => "存档",
            CopyGroup::Packs => "资源包",
            CopyGroup::Shaders => "光影包",
            CopyGroup::Config => "配置",
        }
    }
}

/// 一个能勾选带过去的条目。
///
/// `path` 是**相对实例根目录**的路径（`mods/sodium.jar`、`saves/新世界`）。
/// 用相对路径而不是绝对路径：勾选状态要跨一次重扫活下来，绝对路径换个盘符
/// 就全失效了。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyItem {
    pub path: PathBuf,
    /// 界面上写的那一行字，通常就是名字。
    pub label: String,
    pub group: CopyGroup,
    pub files: usize,
    pub bytes: u64,
    pub is_dir: bool,
}

/// 升级之后没能跟过来的模组。
///
/// 分成两种，界面上得分开说：
///
/// - `carried_over = false`：认得出项目，但新底座上没有能装的版本，压根没带过去；
/// - `carried_over = true`：认不出是什么（自己编译、自己改过），原样带过去了，
///   但它在新版本上很可能跑不起来。
///
/// 这两种都不能自作主张地「删掉」，差别只在带不带。
#[derive(Debug, Clone)]
pub struct ModGap {
    pub filename: String,
    pub title: Option<String>,
    pub carried_over: bool,
    /// 界面直接显示的一句话。
    pub reason: String,
}

/// 取消时用的标记。execute 看到这个错误会把它翻译成「已取消」而不是失败。
const CANCELLED: &str = "已取消";

/// 一次升级请求。
pub struct UpgradeRequest<'a> {
    /// 游戏根目录（.minecraft）。
    pub game_dir: &'a Path,
    /// 要升级的实例名。
    pub instance: &'a str,
    /// 目标游戏版本（官方 id）。
    pub to_game_version: &'a str,
    /// 新实例名；不给就按「原名-新版本」起，撞名时自动加序号。
    pub target_instance: Option<&'a str>,
    /// 目标加载器种类；不给就沿用原实例那一套（原版实例就还是原版）。
    pub loader_kind: Option<LoaderKind>,
    /// 目标加载器版本；不给就查该游戏版本下的最新稳定版。
    pub loader_version: Option<&'a str>,
    pub mirror: Mirror,
    /// 要带过去的条目（相对实例根目录的路径，见 [`candidates`]）；
    /// 不给就全带。
    pub picks: Option<&'a [String]>,
    /// 纯原版：不装加载器，模组一个都不带。
    ///
    /// 界面上那个「不安装加载器」开关就是它。两件事必须一起做：没有加载器，
    /// 模组装过去只会让游戏一启动就崩。所以这里一并把模组从计划里摘掉，
    /// 而不是装完再让玩家自己发现。
    pub vanilla_only: bool,
}

/// 加载器这一步的计划。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoaderPlan {
    /// 原来那套（纯原版时为 None）。
    pub from: Option<(LoaderKind, String)>,
    pub kind: LoaderKind,
    pub to: String,
}

/// 一个有新版的模组。
#[derive(Debug, Clone)]
pub struct ModPlan {
    pub filename: String,
    pub title: Option<String>,
    pub slug: Option<String>,
    pub current: Option<String>,
    pub latest: modupdate::Latest,
}

/// 升级计划。plan 的产物，execute 的输入，也是界面上要摊开的那张清单。
#[derive(Debug, Clone)]
pub struct UpgradePlan {
    pub game_dir: PathBuf,
    pub source_instance: String,
    pub target_instance: String,
    pub from_game_version: String,
    pub to_game_version: String,
    pub mirror: Mirror,
    /// 新底座是不是早就装好了（装过就不重下）。
    pub base_installed: bool,
    pub loader: Option<LoaderPlan>,
    pub copies: Vec<CopyItem>,
    pub copy_files: usize,
    pub copy_bytes: u64,
    pub mods: Vec<ModPlan>,
    /// 跟不过去的模组，升级完要摊给玩家看。
    pub mod_gaps: Vec<ModGap>,
    pub warnings: Vec<String>,
}

impl UpgradePlan {
    /// 一句话概括，日志与界面标题都能用。
    pub fn summary(&self) -> String {
        let loader = match &self.loader {
            Some(plan) => match &plan.from {
                Some((kind, version)) if *kind == plan.kind => {
                    format!("{} {} → {}", plan.kind.label(), version, plan.to)
                }
                Some((kind, version)) => format!(
                    "{} {} → {} {}",
                    kind.label(),
                    version,
                    plan.kind.label(),
                    plan.to
                ),
                None => format!("{} {}", plan.kind.label(), plan.to),
            },
            None => "纯原版".to_string(),
        };
        format!(
            "{} → {}（{}），复制 {} 个文件 / {:.1} MB，{} 个模组有新版本",
            self.from_game_version,
            self.to_game_version,
            loader,
            self.copy_files,
            self.copy_bytes as f64 / 1_048_576.0,
            self.mods.len()
        )
    }
}

/// 升级过程中报给界面的进度。
#[derive(Debug, Clone)]
pub enum UpgradeProgress {
    /// 阶段说明（「安装 Minecraft 1.21.1」）。
    Stage(String),
    /// 能算比例的下载。
    Tick {
        done: usize,
        total: usize,
        bytes: u64,
    },
    /// 说不清进度的阶段（跑 Forge/NeoForge 的 java 安装器）。
    Working(String),
    /// 复制玩家数据。
    Copy {
        done: usize,
        total: usize,
        bytes: u64,
    },
}

/// 执行阶段的参数。
pub struct RunConfig<'a> {
    pub concurrency: usize,
    pub limit_kbps: Option<u32>,
    pub cancel: &'a CancelToken,
}

/// 升级结果。
#[derive(Debug, Clone)]
pub struct UpgradeReport {
    pub instance: String,
    pub game_version: String,
    pub loader: Option<(LoaderKind, String)>,
    pub copied: usize,
    pub copied_bytes: u64,
    pub mods_updated: usize,
    /// 单个模组没换成的（不影响其它模组）
    pub mod_failures: Vec<String>,
    /// 压根没跟过来的模组，见 [`ModGap`]。
    pub mod_gaps: Vec<ModGap>,
    pub cancelled: bool,
}

impl UpgradeReport {
    fn cancelled(plan: &UpgradePlan) -> UpgradeReport {
        UpgradeReport {
            instance: plan.target_instance.clone(),
            game_version: plan.to_game_version.clone(),
            loader: plan.loader.as_ref().map(|p| (p.kind, p.to.clone())),
            copied: 0,
            copied_bytes: 0,
            mods_updated: 0,
            mod_failures: Vec::new(),
            mod_gaps: plan.mod_gaps.clone(),
            cancelled: true,
        }
    }
}

/// 拟一份升级计划。只读盘、只查网络，不动任何文件。
pub fn plan(req: &UpgradeRequest<'_>, on_log: &mut dyn FnMut(&str)) -> Result<UpgradePlan, String> {
    let game_dir = req.game_dir;
    if !install::is_installed(game_dir, req.instance) {
        return Err(format!(
            "未找到实例 {}：versions 目录中缺少其版本清单",
            req.instance
        ));
    }
    let from_game_version = install::instance_game_version(game_dir, req.instance)
        .ok_or_else(|| format!("无法识别 {} 对应的 Minecraft 版本", req.instance))?;
    let to_game_version = req.to_game_version.trim().to_string();
    if to_game_version.is_empty() {
        return Err("目标游戏版本为空".to_string());
    }
    if !is_newer(&to_game_version, &from_game_version) {
        return Err(format!(
            "{} 并不高于 {}。如需回退到旧版本，请直接安装该版本的实例。",
            to_game_version, from_game_version
        ));
    }

    // 新实例名：默认「原名-新版本」，撞名就加序号，别悄悄覆盖别人的实例。
    let wanted = req
        .target_instance
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{}-{}", req.instance, to_game_version));
    if !install::is_valid_instance_name(&wanted) {
        return Err(format!(
            "{} 不能用作实例名（不可包含路径分隔符等字符）",
            wanted
        ));
    }
    let mut warnings = Vec::new();
    let target_instance = unique_target(game_dir, &wanted);
    if target_instance != wanted {
        warnings.push(format!(
            "{} 已存在同名实例，新实例将改用 {}",
            wanted, target_instance
        ));
    }

    // 加载器：沿用原来那套，除非请求里明确换了种类。
    // 「不安装加载器」在界面上是把种类锁成「纯原版」传进来的（None），
    // 但这里不能再往回退到原实例那一套 —— 那正好会把玩家刚关掉的东西装回去。
    let existing = loader::detect_installed(game_dir, req.instance);
    let kind = if req.vanilla_only {
        None
    } else {
        req.loader_kind.or(existing.as_ref().map(|(kind, _)| *kind))
    };
    let loader_plan = match kind {
        None => None,
        Some(kind) => {
            let asked = req
                .loader_version
                .map(str::trim)
                .filter(|version| !version.is_empty());
            let to = match asked {
                Some(version) => version.to_string(),
                None => {
                    on_log(&format!(
                        "正在查询 {} 在 {} 下的最新版本…",
                        kind.label(),
                        to_game_version
                    ));
                    latest_loader(kind, &to_game_version, req.mirror)?
                }
            };
            Some(LoaderPlan {
                from: existing,
                kind,
                to,
            })
        }
    };

    // 底座：有加载器时它必须以官方名装一份（加载器要 inheritsFrom 到它），
    // 纯原版则直接装成新实例本身。
    let base_instance = match &loader_plan {
        Some(_) => to_game_version.clone(),
        None => target_instance.clone(),
    };
    let base_installed = install::is_installed(game_dir, &base_instance);
    if base_installed {
        on_log(&format!("{} 已安装，本次跳过底座下载", base_instance));
    }

    let source_root = instance::game_dir_for(
        game_dir,
        req.instance,
        instance::detect_mode(game_dir, req.instance),
    );
    let all = candidates(game_dir, req.instance);
    let picked: Option<Vec<PathBuf>> = req.picks.map(|list| {
        list.iter()
            .map(|one| PathBuf::from(one.trim()))
            .filter(|one| !one.as_os_str().is_empty())
            .collect()
    });
    // 没给清单就是全带；给了就只认清单里的那些（清单里已经没有的路径自然落空）。
    let asked = |path: &Path| match &picked {
        Some(list) => list.iter().any(|one| one == path),
        None => true,
    };
    if let Some(list) = &picked {
        let missing: Vec<String> = list
            .iter()
            .filter(|one| !source_root.join(one).exists())
            .map(|one| one.display().to_string())
            .collect();
        if !missing.is_empty() {
            warnings.push(format!(
                "以下条目在实例中已不存在，已跳过：{}",
                missing.join("、")
            ));
        }
    }

    // 停用的模组不带：玩家是特意关掉它的，升级却把它悄悄带进新实例并加载，
    // 等于替他把开关拨回去了。只在 warnings 里说一声，不打扰主流程。
    let disabled_mods = instance::list_files(&source_root.join("mods"), &["disabled"])
        .into_iter()
        .filter(|item| instance::is_disabled(&item.path))
        .count();
    if disabled_mods > 0 && !req.vanilla_only {
        warnings.push(format!(
            "{} 个已停用的模组未迁移；如仍需要，请在新实例中重新启用",
            disabled_mods
        ));
    }

    // 模组：按文件指纹反查。要分三种情况，别混成一个「没有新版」：
    // 有新版本（换掉）、新版本上压根不存在（不带、记进 gaps）、认不出（带、也记一条）。
    let loaders: Vec<String> = loader_plan
        .as_ref()
        .map(|p| vec![p.kind.id().to_string()])
        .unwrap_or_default();
    let mods_dir = modrinth::mods_dir(game_dir, req.instance);
    let files: Vec<PathBuf> = if req.vanilla_only {
        Vec::new()
    } else {
        instance::list_files(&mods_dir, &["jar"])
            .into_iter()
            .map(|item| item.path)
            .collect()
    };
    let checks = if files.is_empty() {
        Vec::new()
    } else {
        on_log(&format!(
            "正在检查 {} 个模组在 {} 上的最新版本…",
            files.len(),
            to_game_version
        ));
        let mut last = String::new();
        modupdate::scan(&files, &loaders, &to_game_version, |_, _, what| {
            if what != last {
                last = what.to_string();
                on_log(what);
            }
        })
    };

    let mut mods: Vec<ModPlan> = Vec::new();
    let mut mod_gaps: Vec<ModGap> = Vec::new();
    let mut dropped: Vec<PathBuf> = Vec::new();
    for check in checks {
        let path = PathBuf::from(format!("mods/{}", check.filename));
        // 玩家自己没勾这个模组的，就别替他念叨了。
        if !asked(&path) {
            continue;
        }
        if !check.available {
            dropped.push(path);
            mod_gaps.push(ModGap {
                filename: check.filename,
                title: check.title,
                carried_over: false,
                reason: format!("{} 上没有可用版本，未予迁移", to_game_version),
            });
            continue;
        }
        if check.title.is_none() {
            mod_gaps.push(ModGap {
                filename: check.filename.clone(),
                title: None,
                carried_over: true,
                reason: "无法识别该模组，已原样迁移；该模组在新版本上可能无法运行".to_string(),
            });
        }
        if let Some(latest) = check.latest {
            mods.push(ModPlan {
                filename: check.filename,
                title: check.title,
                slug: check.slug,
                current: check.current,
                latest,
            });
        }
    }

    let mut copies: Vec<CopyItem> = all
        .into_iter()
        .filter(|item| asked(&item.path))
        .filter(|item| !dropped.contains(&item.path))
        .collect();
    // 不带模组就是真不带：勾选清单里那些 jar 一个都不复制过去。
    // 不能只靠「界面上没勾」—— 计划也可能是别处拼出来的。
    if req.vanilla_only {
        // 顺手记一笔：玩家点完升级可能会奇怪「我的模组呢」，这句就在
        // 完成对话框里替他把话说清楚。
        let left = copies
            .iter()
            .filter(|item| item.group == CopyGroup::Mods)
            .count();
        if left > 0 {
            mod_gaps.push(ModGap {
                filename: String::new(),
                title: None,
                carried_over: false,
                reason: format!(
                    "本次选择了不安装加载器，{} 个模组保留在原实例中，未迁移",
                    left
                ),
            });
        }
        copies.retain(|item| item.group != CopyGroup::Mods);
    }
    let copy_files = copies.iter().map(|item| item.files).sum();
    let copy_bytes = copies.iter().map(|item| item.bytes).sum();

    let plan = UpgradePlan {
        game_dir: game_dir.to_path_buf(),
        source_instance: req.instance.to_string(),
        target_instance,
        from_game_version,
        to_game_version,
        mirror: req.mirror,
        base_installed,
        loader: loader_plan,
        copies,
        copy_files,
        copy_bytes,
        mods,
        mod_gaps,
        warnings,
    };
    on_log(&plan.summary());
    Ok(plan)
}

/// 照计划执行：装底座、装加载器、复制玩家数据、换模组。
pub fn execute(
    plan: &UpgradePlan,
    config: &RunConfig<'_>,
    on_progress: &(dyn Fn(UpgradeProgress) + Send + Sync),
    on_log: &mut dyn FnMut(&str),
) -> Result<UpgradeReport, String> {
    if config.cancel.is_cancelled() {
        return Ok(UpgradeReport::cancelled(plan));
    }
    let target_dir = instance::version_dir(&plan.game_dir, &plan.target_instance);
    match run_steps(plan, config, on_progress, on_log) {
        Ok(mut report) => {
            if config.cancel.is_cancelled() {
                report.cancelled = true;
            }
            Ok(report)
        }
        Err(error) => {
            // 新实例是这一轮才建出来的，出错就整个删掉 —— 留一个装了一半的
            // 实例比什么都不留更糟：界面上它看着能启动，进去就崩。
            if config.cancel.is_cancelled() {
                rollback(&target_dir, on_log);
                return Ok(UpgradeReport::cancelled(plan));
            }
            rollback(&target_dir, on_log);
            Err(error)
        }
    }
}

fn run_steps(
    plan: &UpgradePlan,
    config: &RunConfig<'_>,
    on_progress: &(dyn Fn(UpgradeProgress) + Send + Sync),
    on_log: &mut dyn FnMut(&str),
) -> Result<UpgradeReport, String> {
    let target_dir = instance::version_dir(&plan.game_dir, &plan.target_instance);

    // 一、底座
    if plan.base_installed {
        on_log(&format!("{} 已安装，本次跳过", plan.to_game_version));
    } else {
        on_progress(UpgradeProgress::Stage(format!(
            "正在安装 Minecraft {}",
            plan.to_game_version
        )));
        install_base(plan, config, on_progress, on_log)?;
    }
    if config.cancel.is_cancelled() {
        return Err(CANCELLED.to_string());
    }

    // 二、加载器
    if let Some(loader_plan) = &plan.loader {
        on_progress(UpgradeProgress::Stage(format!(
            "正在安装 {} {}",
            loader_plan.kind.label(),
            loader_plan.to
        )));
        install_loader(plan, loader_plan, config, on_progress, on_log)?;
        if config.cancel.is_cancelled() {
            return Err(CANCELLED.to_string());
        }
    }

    // 三、玩家数据
    //
    // 先把这个实例的目录骨架建出来。底座与加载器都会建，但「底座早就装过」
    // 那条路一个文件都不落，不建目录就没地方复制。
    instance::ensure_instance(&plan.game_dir, &plan.target_instance)
        .map_err(|e| format!("无法创建新实例目录：{}", e))?;
    on_progress(UpgradeProgress::Stage("正在复制存档与配置".to_string()));
    let (copied, copied_bytes) = copy_all(plan, config, on_progress, on_log)?;
    if config.cancel.is_cancelled() {
        return Err(CANCELLED.to_string());
    }

    // 四、模组
    let (mods_updated, mod_failures) =
        update_mods(plan, target_dir.as_path(), config, on_progress, on_log)?;

    Ok(UpgradeReport {
        instance: plan.target_instance.clone(),
        game_version: plan.to_game_version.clone(),
        loader: plan.loader.as_ref().map(|p| (p.kind, p.to.clone())),
        copied,
        copied_bytes,
        mods_updated,
        mod_failures,
        mod_gaps: plan.mod_gaps.clone(),
        cancelled: false,
    })
}

/// 装新底座的原版。
fn install_base(
    plan: &UpgradePlan,
    config: &RunConfig<'_>,
    on_progress: &(dyn Fn(UpgradeProgress) + Send + Sync),
    on_log: &mut dyn FnMut(&str),
) -> Result<(), String> {
    // 有加载器时装成官方名（加载器要 inheritsFrom 到它），纯原版直接装成新实例。
    let instance_name = match &plan.loader {
        Some(_) => plan.to_game_version.clone(),
        None => plan.target_instance.clone(),
    };

    let manifest = install::fetch_manifest_preferring_official(plan.mirror)?;
    let summary = manifest.find(&plan.to_game_version).ok_or_else(|| {
        format!(
            "官方版本清单中不含 {}，版本号可能有误",
            plan.to_game_version
        )
    })?;
    on_log(&format!("正在下载 {} 的版本清单…", plan.to_game_version));
    let version_json =
        install::fetch_control_document(&summary.url, summary.sha1.as_deref(), plan.mirror)?;

    let parsed = crate::version::parse_version(&version_json)
        .map_err(|e| format!("解析版本 JSON 失败：{}", e))?;
    let index_text = match &parsed.asset_index.url {
        Some(url) => {
            on_log("正在下载资源索引…");
            Some(install::fetch_control_document(
                url,
                parsed.asset_index.sha1.as_deref(),
                plan.mirror,
            )?)
        }
        None => None,
    };

    let ctx = crate::rules::RuleContext::current();
    let install_plan = install::plan_install_as(
        &plan.game_dir,
        &version_json,
        index_text.as_deref(),
        &ctx,
        Some(&instance_name),
    )?;
    on_log(&format!(
        "需要下载 {} 个文件，约 {:.1} MB",
        install_plan.items.len(),
        install_plan.total_bytes as f64 / 1_048_576.0
    ));

    let total = install_plan.items.len();
    let budget = Budget::new(config.limit_kbps);
    let report = install::execute_install_live(
        &install_plan,
        config.concurrency,
        &plan.mirror,
        &budget,
        config.cancel,
        &|event| {
            if let install::InstallProgress::Tick { done, bytes, .. } = event {
                on_progress(UpgradeProgress::Tick { done, total, bytes });
            }
        },
    )?;
    if report.cancelled {
        return Err(CANCELLED.to_string());
    }
    if !report.is_success() {
        let first = report
            .failures
            .first()
            .map(|(path, reason)| format!("{}（{}）", path.display(), reason))
            .unwrap_or_default();
        return Err(format!(
            "{} 个文件下载失败，首个失败项为 {}",
            report.failed, first
        ));
    }
    on_log(&format!("底座安装完成：{}", instance_name));
    Ok(())
}

/// 把加载器装到新实例上。
fn install_loader(
    plan: &UpgradePlan,
    loader_plan: &LoaderPlan,
    config: &RunConfig<'_>,
    on_progress: &(dyn Fn(UpgradeProgress) + Send + Sync),
    on_log: &mut dyn FnMut(&str),
) -> Result<(), String> {
    let progress = |event: LoaderProgress| match event {
        LoaderProgress::Tick { done, total, bytes } => {
            on_progress(UpgradeProgress::Tick { done, total, bytes });
        }
        LoaderProgress::Working(what) => on_progress(UpgradeProgress::Working(what)),
    };
    let mut line = |text: &str| on_log(text);

    let outcome = match loader_plan.kind {
        LoaderKind::Fabric => loader::install_fabric(
            &plan.game_dir,
            &plan.to_game_version,
            &loader_plan.to,
            &plan.mirror,
            config.concurrency,
            Some(&plan.target_instance),
            config.cancel,
            &progress,
            &mut line,
        )?,
        LoaderKind::Forge => loader::install_forge(
            &plan.game_dir,
            &plan.to_game_version,
            &loader_plan.to,
            plan.mirror,
            Some(&plan.target_instance),
            config.cancel,
            &progress,
            &mut line,
        )?,
        LoaderKind::NeoForge => loader::install_neoforge(
            &plan.game_dir,
            &loader_plan.to,
            plan.mirror,
            Some(&plan.target_instance),
            config.cancel,
            &progress,
            &mut line,
        )?,
    };
    if outcome.cancelled {
        return Err(CANCELLED.to_string());
    }
    if outcome.instance != plan.target_instance {
        // 安装器自己决定了目录名，只能搬回来。搬不动就别往下走：数据会复制到
        // 一个不存在的实例里。
        install::rename_instance(&plan.game_dir, &outcome.instance, &plan.target_instance)?;
    }
    on_log(&format!(
        "加载器安装完成：{} {}",
        loader_plan.kind.label(),
        loader_plan.to
    ));
    Ok(())
}

/// 把玩家数据复制到新实例。
fn copy_all(
    plan: &UpgradePlan,
    config: &RunConfig<'_>,
    on_progress: &(dyn Fn(UpgradeProgress) + Send + Sync),
    on_log: &mut dyn FnMut(&str),
) -> Result<(usize, u64), String> {
    let source_root = instance::game_dir_for(
        &plan.game_dir,
        &plan.source_instance,
        instance::detect_mode(&plan.game_dir, &plan.source_instance),
    );
    let target_dir = instance::version_dir(&plan.game_dir, &plan.target_instance);
    let total = plan.copy_files;
    let mut done = 0usize;
    let mut bytes = 0u64;

    let mut sink = |path: &Path, size: u64| -> Result<(), String> {
        if config.cancel.is_cancelled() {
            return Err(CANCELLED.to_string());
        }
        done += 1;
        bytes += size;
        on_progress(UpgradeProgress::Copy { done, total, bytes });
        let _ = path;
        Ok(())
    };

    for item in &plan.copies {
        let from = source_root.join(&item.path);
        if !from.exists() {
            continue;
        }
        let to = target_dir.join(&item.path);
        if item.is_dir {
            copy_tree(&from, &to, &mut sink)?;
        } else {
            if let Some(parent) = to.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("无法创建目录 {}：{}", parent.display(), e))?;
            }
            std::fs::copy(&from, &to)
                .map_err(|e| format!("无法复制 {}：{}", from.display(), e))?;
            sink(&to, item.bytes)?;
        }
    }
    on_log(&format!(
        "已复制 {} 个文件（{:.1} MB）",
        done,
        bytes as f64 / 1_048_576.0
    ));
    Ok((done, bytes))
}

/// 把新实例里的模组换成能跑的新版。
fn update_mods(
    plan: &UpgradePlan,
    target_dir: &Path,
    config: &RunConfig<'_>,
    on_progress: &(dyn Fn(UpgradeProgress) + Send + Sync),
    on_log: &mut dyn FnMut(&str),
) -> Result<(usize, Vec<String>), String> {
    if plan.mods.is_empty() {
        return Ok((0, Vec::new()));
    }
    let mods_dir = target_dir.join("mods");
    let total = plan.mods.len();
    let mut updated = 0usize;
    let mut failures = Vec::new();

    for (index, item) in plan.mods.iter().enumerate() {
        if config.cancel.is_cancelled() {
            return Err(CANCELLED.to_string());
        }
        on_progress(UpgradeProgress::Stage(format!(
            "正在更新模组 {}/{}：{}",
            index + 1,
            total,
            item.title.as_deref().unwrap_or(&item.filename)
        )));
        let old = mods_dir.join(&item.filename);
        if !old.is_file() {
            // 复制那一步可能因为玩家没带 mods 而少了它，算失败但不算致命。
            failures.push(format!("{}：新实例中缺少该文件", item.filename));
            continue;
        }
        let chinese = item.slug.as_deref().and_then(crate::modzh::file_label);
        match modupdate::replace(&old, &item.latest, chinese.as_deref()) {
            Ok(dest) => {
                updated += 1;
                on_log(&format!(
                    "{} → {}",
                    item.filename,
                    dest.file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("?")
                ));
            }
            Err(error) => failures.push(format!("{}：{}", item.filename, error)),
        }
    }
    Ok((updated, failures))
}

/// 出错或取消时把新实例整个删掉。
fn rollback(target_dir: &Path, on_log: &mut dyn FnMut(&str)) {
    if !target_dir.exists() {
        return;
    }
    match std::fs::remove_dir_all(target_dir) {
        Ok(()) => on_log(&format!("已清理未完成的 {}", target_dir.display())),
        Err(error) => on_log(&format!(
            "{} 未能完全删除（{}），可手动删除",
            target_dir.display(),
            error
        )),
    }
}

/// 候选名撞了实例就加序号。
fn unique_target(game_dir: &Path, wanted: &str) -> String {
    let taken = |name: &str| instance::version_dir(game_dir, name).exists();
    if !taken(wanted) {
        return wanted.to_string();
    }
    for index in 2..1000 {
        let candidate = format!("{}-{}", wanted, index);
        if !taken(&candidate) {
            return candidate;
        }
    }
    wanted.to_string()
}

/// 目标版本是不是真的比当前版本新。
pub fn is_newer(candidate: &str, current: &str) -> bool {
    loader::compare_versions(candidate, current) == std::cmp::Ordering::Greater
}

/// 查某个游戏版本下最新的加载器版本。优先稳定版。
fn latest_loader(kind: LoaderKind, game_version: &str, mirror: Mirror) -> Result<String, String> {
    let list = loader::list_versions(kind, game_version, mirror)?;
    let picked = list
        .iter()
        .find(|item| item.stable)
        .or_else(|| list.first())
        .ok_or_else(|| format!("{} 在 {} 下没有可用的版本", kind.label(), game_version))?;
    Ok(picked.version.clone())
}

/// 摊开一份实例里所有能带过去的东西。
///
/// 逐条列而不是「整个 mods 目录」：跨大版本时总有几个模组带不过去，得让玩家
/// 自己挑；存档一个世界一条、资源包光影包各一条、配置整目录一条。
///
/// 实例里没有的条目不会出现——界面上不该有一行「点了没反应」的东西。
///
/// 路径一律用 `/` 拼（`mods/sodium.jar`）：它在 Windows 上也是合法分隔符，
/// 而勾选状态是拿这个字符串存下来再比对的，分隔符一抖就对不上了。
pub fn candidates(game_dir: &Path, instance: &str) -> Vec<CopyItem> {
    let root = instance::game_dir_for(
        game_dir,
        instance,
        instance::detect_mode(game_dir, instance),
    );
    let mut out = Vec::new();

    for item in instance::list_files(&root.join("mods"), &["jar"]) {
        push(
            &mut out,
            &root,
            format!("mods/{}", item.name),
            CopyGroup::Mods,
            false,
        );
    }
    for item in instance::list_dirs(&root.join("saves")) {
        push(
            &mut out,
            &root,
            format!("saves/{}", item.name),
            CopyGroup::Worlds,
            true,
        );
    }
    for item in instance::list_packs(&root.join("resourcepacks")) {
        push(
            &mut out,
            &root,
            format!("resourcepacks/{}", item.name),
            CopyGroup::Packs,
            item.is_dir,
        );
    }
    for item in instance::list_shaderpacks(&root.join("shaderpacks")) {
        push(
            &mut out,
            &root,
            format!("shaderpacks/{}", item.name),
            CopyGroup::Shaders,
            item.is_dir,
        );
    }
    for name in ["config", "defaultconfigs", "kubejs", "scripts"] {
        push(&mut out, &root, name.to_string(), CopyGroup::Config, true);
    }
    for name in ["options.txt", "servers.dat"] {
        push(&mut out, &root, name.to_string(), CopyGroup::Config, false);
    }
    out
}

/// 量一条并收进清单；不在、类型不对的不收。
fn push(out: &mut Vec<CopyItem>, root: &Path, relative: String, group: CopyGroup, is_dir: bool) {
    let path = PathBuf::from(&relative);
    let full = root.join(&path);
    if is_dir {
        if !full.is_dir() {
            return;
        }
    } else if !full.is_file() {
        return;
    }
    let label = full
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(relative.as_str())
        .to_string();
    let (files, bytes) = if is_dir {
        measure(&full)
    } else {
        (
            1,
            std::fs::metadata(&full).map(|meta| meta.len()).unwrap_or(0),
        )
    };
    out.push(CopyItem {
        path,
        label,
        group,
        files,
        bytes,
        is_dir,
    });
}

/// 只数不读：打开对话框时就要把大小摆出来。
fn measure(dir: &Path) -> (usize, u64) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return (0, 0);
    };
    let mut files = 0usize;
    let mut bytes = 0u64;
    for entry in read.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if junk(&name) {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            let (inner_files, inner_bytes) = measure(&path);
            files += inner_files;
            bytes += inner_bytes;
        } else if let Ok(meta) = entry.metadata() {
            files += 1;
            bytes += meta.len();
        }
    }
    (files, bytes)
}

/// 递归复制，每落一个文件回报一次（用来算进度、顺便检查取消）。
fn copy_tree<F>(from: &Path, to: &Path, sink: &mut F) -> Result<(), String>
where
    F: FnMut(&Path, u64) -> Result<(), String>,
{
    std::fs::create_dir_all(to).map_err(|e| format!("无法创建目录 {}：{}", to.display(), e))?;
    let Ok(read) = std::fs::read_dir(from) else {
        return Ok(());
    };
    let mut entries: Vec<_> = read.flatten().collect();
    // 排一下序，同样的实例每次复制出来的顺序一致，出问题好比对。
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if junk(&name) {
            continue;
        }
        let source = entry.path();
        let dest = to.join(&name);
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            copy_tree(&source, &dest, sink)?;
        } else if meta.is_file() {
            std::fs::copy(&source, &dest)
                .map_err(|e| format!("无法复制 {}：{}", source.display(), e))?;
            sink(&dest, meta.len())?;
        }
        // 符号链接之类的一律跳过：复制过去指向的还是原路径，等于没复制。
    }
    Ok(())
}

/// 下载残留、编辑器临时文件，不是玩家装进去的东西。
fn junk(name: &str) -> bool {
    name.starts_with('.')
        || name.ends_with(".part")
        || name.ends_with(".lock")
        || name.ends_with(".tmp")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_newer_game_version_is_accepted() {
        assert!(is_newer("1.21.4", "1.21.1"));
        assert!(is_newer("26.3", "1.20.1"));
        assert!(!is_newer("1.21.1", "1.21.1"));
        assert!(!is_newer("1.20.1", "1.21.1"));
    }

    #[test]
    fn a_taken_instance_name_gets_a_number() {
        let dir = crate::testutil::fresh_dir("upgrade-name");
        let first = unique_target(&dir, "demo-1.21.4");
        assert_eq!(first, "demo-1.21.4");

        std::fs::create_dir_all(instance::version_dir(&dir, "demo-1.21.4")).unwrap();
        assert_eq!(unique_target(&dir, "demo-1.21.4"), "demo-1.21.4-2");

        std::fs::create_dir_all(instance::version_dir(&dir, "demo-1.21.4-2")).unwrap();
        assert_eq!(unique_target(&dir, "demo-1.21.4"), "demo-1.21.4-3");
    }

    #[test]
    fn candidates_list_one_row_per_thing() {
        let game = crate::testutil::fresh_dir("upgrade-candidates");
        let root = instance::version_dir(&game, "demo");
        std::fs::create_dir_all(root.join("mods")).unwrap();
        std::fs::write(root.join("mods/sodium.jar"), b"aaa").unwrap();
        std::fs::write(root.join("mods/sodium.jar.part"), b"partial").unwrap();
        // 停用的模组不算「能带过去的东西」：玩家是特意关掉的，
        // 带进新实例并加载等于替他把开关拨回去了。
        std::fs::write(root.join("mods/lithium.jar.disabled"), b"bb").unwrap();
        std::fs::create_dir_all(root.join("saves/world/region")).unwrap();
        std::fs::write(root.join("saves/world/level.dat"), b"12345").unwrap();
        std::fs::write(root.join("saves/world/region/r.0.0.mca"), b"1234567890").unwrap();
        std::fs::write(root.join("options.txt"), b"lang:zh_cn").unwrap();
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(root.join("config/a.toml"), b"x").unwrap();

        let items = candidates(&game, "demo");
        let paths: Vec<String> = items
            .iter()
            .map(|item| item.path.to_string_lossy().replace('\\', "/"))
            .collect();
        assert_eq!(
            paths,
            vec!["mods/sodium.jar", "saves/world", "config", "options.txt"]
        );
        // 实例里没有的东西根本不出现，界面才不会有一行点了没反应的东西
        assert!(!paths.iter().any(|path| path.contains("resourcepacks")));

        let world = items
            .iter()
            .find(|item| item.path == *"saves/world")
            .unwrap();
        assert!(world.is_dir);
        assert_eq!(world.group, CopyGroup::Worlds);
        assert_eq!(world.label, "world");
        assert_eq!(world.files, 2);
        assert_eq!(world.bytes, 15);

        let options = items
            .iter()
            .find(|item| item.path == *"options.txt")
            .unwrap();
        assert!(!options.is_dir);
        assert_eq!(options.group, CopyGroup::Config);
        // "lang:zh_cn" 是 10 个字节，别拿字符数当字节数
        assert_eq!(options.bytes, 10);
    }

    #[test]
    fn copying_keeps_nested_dirs_and_drops_download_junk() {
        let dir = crate::testutil::fresh_dir("upgrade-copy");
        let from = dir.join("mods");
        std::fs::create_dir_all(from.join("nested")).unwrap();
        std::fs::write(from.join("a.jar"), b"aaa").unwrap();
        std::fs::write(from.join("nested/b.jar"), b"bb").unwrap();
        std::fs::write(from.join("c.jar.part"), b"partial").unwrap();
        std::fs::write(from.join(".hidden"), b"x").unwrap();

        let to = dir.join("out");
        let mut seen: Vec<String> = Vec::new();
        let mut sink = |path: &Path, _size: u64| -> Result<(), String> {
            // 分隔符随平台走，比对前统一成 /，不然这条测试在 Windows 上必挂
            seen.push(
                path.strip_prefix(&to)
                    .unwrap_or(path)
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
            Ok(())
        };
        copy_tree(&from, &to, &mut sink).unwrap();

        assert_eq!(seen, vec!["a.jar".to_string(), "nested/b.jar".to_string()]);
        assert!(to.join("nested/b.jar").is_file());
        // 半截的下载文件与隐藏文件都不该被复制过去
        assert!(!to.join("c.jar.part").exists());
        assert!(!to.join(".hidden").exists());
    }

    #[test]
    fn every_candidate_has_its_own_path() {
        // 勾选状态就是拿路径当键的：两条同路径的条目会让勾一个动两个。
        let game = crate::testutil::fresh_dir("upgrade-unique-path");
        let root = instance::version_dir(&game, "demo");
        std::fs::create_dir_all(root.join("mods")).unwrap();
        std::fs::write(root.join("mods/a.jar"), b"a").unwrap();
        std::fs::write(root.join("mods/b.jar"), b"b").unwrap();
        std::fs::create_dir_all(root.join("saves/one")).unwrap();
        std::fs::create_dir_all(root.join("saves/two")).unwrap();
        std::fs::create_dir_all(root.join("config")).unwrap();

        let items = candidates(&game, "demo");
        let mut seen = std::collections::HashSet::new();
        for item in &items {
            assert!(!item.label.is_empty());
            assert!(seen.insert(item.path.clone()), "{:?} 重复了", item.path);
        }
        assert_eq!(items.len(), 5);
    }
}
