//! 「资源下载」页：从 Modrinth 逛模组并装进某个实例。
//!
//! 和「下载版本」页一样，这里**不碰网络**：它只把玩家选的条件整理成
//! [`Action`]，真正发请求、下载、落盘由 `main.rs` 拿到动作后跑在后台线程里。
//! 这样列表滚动时不会因为一个请求卡住整帧。
//!
//! 图标走 [`crate::icons`]：Modrinth 给的多是 webp，那边用 `image` crate
//! 解码、按项目 id 缓存纹理；这边只管「这一格有没有图可画」，没有就画占位。

use std::collections::HashMap;

use egui::{Align2, Color32, CornerRadius, FontId, RichText, Sense, Stroke, StrokeKind, Vec2};

use aicraft_core::loader::LoaderKind;
use aicraft_core::modrinth::{
    DependencyKind, ModDetail, ModFile, ModHit, ModVersion, ProjectKind, Sort,
};

use crate::icons;
use crate::theme;

/// 一页能装多少条，给玩家自己挑。
///
/// 5 到 100：5 适合一屏一屏地细看，100 适合先扫一遍再决定。
/// Modrinth 单次最多给 100，再多就得再翻一页。
const PAGE_CHOICES: [usize; 6] = [5, 10, 15, 20, 50, 100];

/// 默认每页 20 条 —— 滚两屏的量，也是 Modrinth 自己的默认值。
const DEFAULT_PAGE: usize = 20;

/// 底部翻页这一行的高度。
///
/// 写成常量而不是让内容自己撑：列表要先扣掉「间距 + 这一行」，
/// 扣错了这一行就会被挤出可视区 —— 之前扣的是 34、实际要画 40，
/// 于是条子底边压到窗口外面，最后几个像素被裁掉。
const PAGER_H: f32 = 32.0;

/// 列表与翻页行之间的间距。
const PAGER_GAP: f32 = 6.0;

/// 「正在获取…列表」那张占位卡的边长。
///
/// 不跟结果卡片一样铺满：它只说明「这里等一下」，铺满会让人以为那一整块
/// 已经是结果了。做成正方形 —— 176 见方，转圈和提示一起落在正中间，
/// 不像一条横幅那样把视线往两边拉。
///
/// 一路从 320 收到 252、再收到这里：它旁边没有别的卡片可参照，
/// 铺得越大越像内容本身。现在只有一张便签那么大，一眼就知道是占位。
const LOADING_CARD_SIDE: f32 = 176.0;

/// 转圈加那行提示一共占多高，用来把这一小块在方卡里垂直居中。
///
/// 跟着边长一起收：卡片小了一圈，转圈也跟着从 28 收到 18，这一小块
/// 现在约 18 + 5 + 一行字，写大了居中的留白会偏。
const LOADING_BLOCK_H: f32 = 38.0;

/// 结果卡片的高度。固定下来，滚动条才不会因为标题长短一跳一跳。
const ROW_H: f32 = 82.0;

/// 卡片左边那块图标的边长。
///
/// 和 `ROW_H` 一起定死：模组图标原始尺寸从 32 到 512 都有，让它们自己撑开
/// 会让列表里的字高低乱跳。
const ICON_SIZE: f32 = 52.0;

/// 图标四个角的圆角。和卡片本身的 10 错开一点，看着才像「嵌在里面」。
const ICON_ROUNDING: u8 = theme::RADIUS_CONTROL;

/// 详情页头部的图标比列表里大一号。
const DETAIL_ICON: f32 = 64.0;

/// 详情页里简介正文最多占多高。再长就让它在自己的框里滚，
/// 否则一个写了几千字的模组说明会把「所有版本」挤到屏幕外。
const BODY_MAX_H: f32 = 150.0;

/// 简介摊开 / 收起要走多久。
///
/// 和分组展开（`GROUP_ANIM_SECS`）同一个数：两者都在同一张详情页上，
/// 一个快一个慢会显得各走各的。
const BODY_ANIM_SECS: f32 = theme::MID_SECS;

/// 页面状态（全是界面自己的事，磁盘与网络都不在这儿）。
/// 「返回顶部」正在进行的一段平滑滚动。
///
/// 起点取点击瞬间列表的实际偏移（含惯性/拖动后的位置）；时长按距离定，
/// 每帧按 egui 时钟算偏移。走完、被用户滚动打断、或切页时清掉。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollTopAnim {
    /// 起点的纵向偏移（像素）。
    pub from: f32,
    /// 动画开始的时刻（egui 时钟，秒）。
    pub started: f64,
    /// 总时长（秒）；0 表示关掉了界面动画，下一帧直接到位。
    pub duration: f32,
}

impl ScrollTopAnim {
    /// 从 `from` 起一段回顶动画；关掉界面动画时时长记 0，下一帧一跳到位。
    fn start(from: f32, now: f64, animate: bool) -> Self {
        Self {
            from,
            started: now,
            duration: if animate { scroll_top_duration(from) } else { 0.0 },
        }
    }
}

pub struct State {
    /// 进过这一页没有（第一次进来才自动搜一次）
    pub open: bool,
    /// 现在看的是哪一类（模组 / 资源包 / 光影包）
    pub kind: ProjectKind,
    pub query: String,
    /// `kind.categories()` 里的下标
    pub category: usize,
    /// `None` = 不限加载器
    pub loader: Option<LoaderKind>,
    /// `None` = 全部游戏版本
    pub game_version: Option<String>,
    /// 版本那一格现在是不是输入框。
    ///
    /// 点框里的版本号（不是右端箭头）才换成输入框：官方清单里没有的版本号
    /// （快照、整合包自带的私版）也得能筛，只列官方正式版会把这些全堵死。
    pub version_typing: bool,
    /// 那个输入框里的字。要跨帧留住 —— 每帧新建一个的话，打一个字就没了。
    pub version_input: String,
    /// 刚换成输入框、下一帧要把光标送进去。
    ///
    /// 点版本号那一帧输入框还没画出来，只能记一笔，下一帧再要焦点。
    pub version_focus: bool,
    pub sort: Sort,
    pub hits: Vec<ModHit>,
    pub total: u64,
    pub offset: usize,
    /// 一页装多少条（`PAGE_CHOICES` 里的一个）。改它会回到第一页重搜。
    pub page_size: usize,
    pub loading: bool,
    pub error: Option<String>,
    /// 装进哪个实例（版本目录名）。空 = 还没选。
    pub target: Option<String>,
    /// 数据包装进哪个存档。空 = 还没选。
    ///
    /// 数据包只对某一个存档生效，所以除了实例还要再挑一次存档；
    /// 别的类别不看这个字段。
    pub world: Option<String>,
    /// 上一次同步时主页选中的那个版本。
    ///
    /// 安装目标默认跟着主页走：主页一换版本，这里就跟着换。存下上一次
    /// 同步的值，才能分清「主页换了」和「只是玩家自己在下拉里挑了别的」——
    /// 前者要跟着改，后者得留着。
    pub synced_home: Option<String>,
    /// 从管理页跳过来时钉住的安装目标。
    ///
    /// 主页选中的那个版本未必是玩家正在管理的那一份：在 26.3 的模组页点
    /// 「下载模组」，跳过去却装进主页那个 1.20.1，就完全装错了地方。
    /// 钉住之后 `pick_target` 不再跟主页走，直到玩家自己在下拉里挑别的。
    pinned_target: Option<String>,
    /// 这一趟是从哪一份实例的管理页跳过来的（`None` = 从侧栏正常进来）。
    ///
    /// 侧栏顶上那行返回键本来就写着分组名、点了回首页；从管理页点「下载模组」
    /// 跳过来时，玩家的来路是那一份实例，再回首页就等于把刚在看的东西丢了。
    /// 记下来，那一行才写得对、点得回去。
    pub came_from: Option<String>,
    /// 装完/失败后留一句话在工具栏上，不用去翻日志
    pub notice: Option<(String, bool)>,
    /// 模组图标的纹理（下载与解码在 `main.rs` 的后台线程里跑）
    pub icons: icons::Cache,
    /// 打开了某个模组的详情页时这里是 `Some`
    pub detail: Option<DetailView>,
    /// 正在飞的那次搜索搜的是哪一类。
    ///
    /// 切换分类时旧请求还在路上（一次搜索要几百毫秒），如果不管它，
    /// 迟到的旧结果会把新页面填成上一类的东西。收结果时比对这一项，
    /// 对不上就丢掉并重搜。
    pub searching: Option<ProjectKind>,
    /// 哪一类已经搜过一次了。
    ///
    /// 用来区分「还没来得及搜」和「搜过了但一条都没命中」——后者也是
    /// `hits.is_empty()`，只按结果判空会陷入「搜空 → 以为没搜 → 再搜」的死循环。
    pub searched: Option<ProjectKind>,
    /// 这一批结果开始「逐行进场」的时刻；播完置回 None。
    ///
    /// 跟 `hits` 一起换：新结果到了才重播，翻页或只是滚列表都不重播。
    pub reveal_at: Option<theme::Clock>,
    /// 「返回顶部」正在进行的平滑滚动；没在回顶时为 None。
    ///
    /// 按钮画在滚动区后面，点的那一帧滚动区已经按旧偏移画完了，只能记一笔
    /// 留给后面的帧逐帧推进。只改滚动偏移，不动页码 `offset`、不触发重搜。
    pub scroll_top: Option<ScrollTopAnim>,
    /// 「正在获取…列表」那张占位卡是什么时候出现的；播完置回 None。
    ///
    /// 不复用 `reveal_at`：那个管的是结果卡片的逐行进场，和这张占位卡
    /// 是两条时间轴 —— 结果回来时前者重播，后者该收掉。
    pub loading_at: Option<theme::Clock>,
    /// 打开详情页那一刻：抬头那张卡片从这时起往下落。
    ///
    /// 详情是「子页」，换页时 `head_drop_at` 那份时间只跟着页面走，
    /// 点进某个模组并不会重置它——不另记一份，抬头就会在打开的那一帧
    /// 直接出现在位子上，看不出「又换了一层」。
    pub detail_head_at: Option<theme::Clock>,
}

/// 详情页的状态。
///
/// 详情和版本列表分两次请求（一个接口一份），所以两个字段各自可能是空的：
/// 先到的先显示，另一个还在路上。
pub struct DetailView {
    /// 项目 id，用来认出「晚到的结果是不是当前这一页的」
    pub project: String,
    /// 卡片的标题，详情还没回来时先用它撑住抬头
    pub title: String,
    pub detail: Option<ModDetail>,
    pub versions: Option<Vec<ModVersion>>,
    pub error: Option<String>,
    /// 版本列表的本地筛选（服务端一份全表拉下来，这里过）
    pub loader: Option<LoaderKind>,
    pub game_version: Option<String>,
    /// 「要装进去的那个实例」用的是哪个游戏版本。
    ///
    /// 玩家手动在筛选里选了版本时以他的选择为准（见 `preferred_game`），
    /// 这个只在没选的时候顶上——所以它是「提示」，不是筛选条件。
    pub game_hint: Option<String>,
    /// 「要装进去的那个实例」用的是什么加载器（原版实例是 `None`）。
    ///
    /// 和 `game_hint` 一起决定置顶哪一版：Fabric 实例就置顶 Fabric 版，
    /// 原版实例没有加载器可言，那就把适配这个游戏版本的所有加载器一视同仁。
    pub loader_hint: Option<LoaderKind>,
    /// `game_hint` / `loader_hint` 是按哪一份实例算出来的。
    ///
    /// 和当前安装目标不一致（或还没算过）时 `main.rs` 会重读盘重算；
    /// 认不出游戏版本（`game_hint` 仍是 `None`）也要记下来，免得每帧重读。
    pub hint_target: Option<String>,
    /// 玩家手动开合过的版本分组（键是游戏版本，`true` = 展开）。
    ///
    /// 没点过的分组走默认（见 `group_open`）：跟着当前实例的版本开，
    /// 其余收起来。存「手动改过的」而不是「全部状态」，这样玩家在筛选里
    /// 换了个游戏版本，没动过的分组会自己跟着换，不必逐个再点一遍。
    ///
    /// 同一时刻只会有一组是开的（手风琴，见 `set_group_open`）：这个表里有
    /// `true` 的那一格，就是「玩家亲手推开的那一组」。
    pub toggled: HashMap<String, bool>,
    /// 最新那一版声明了哪些必需前置（见 [`DetailView::required_ids`]）。
    ///
    /// 名字要另发一次批量请求才拿得到，所以这里是空的也不代表没有前置。
    pub required: Vec<RequiredMod>,
    /// 从一个前置点进来的话，这里是来处的 `(project_id, 标题)`。
    ///
    /// 有它时「返回」回到那个模组的详情页，而不是一路退回搜索结果 ——
    /// 玩家顺着「需要前置」点过来，多半还想回原来的地方接着下。
    pub from: Option<(String, String)>,
    /// 详情正文（作者写的那段介绍）是不是摊开着。
    ///
    /// 默认收起来：Modrinth 的长描述动辄几十行，摊在那儿会把版本列表顶到
    /// 屏幕外面去，玩家每次进来第一件事都是往下滚。想看的点右边那颗箭头。
    pub body_open: bool,
}

/// 详情页上「这一版还需要什么」的一行。
///
/// `title` 要等一次批量请求回来才有，所以是 `Option`：名字没到之前先显示
/// 项目 id，玩家至少还能点进去看。
pub struct RequiredMod {
    /// 前置的项目 id。点这一行就是拿它跳详情页，也是图标缓存的键。
    pub id: String,
    /// 短的 URL 名，用来查中文名（`modzh::chinese_name`）。
    pub slug: String,
    pub title: Option<String>,
    /// 图标地址。批量接口回来之前是空，界面上先画一块灰底。
    pub icon_url: Option<String>,
    /// 目标实例的 `mods/` 里是不是已经有它了。
    ///
    /// 判据是「文件名或 jar 里的 id 和 slug 对得上」，只能算「八成装了」——
    /// 所以界面上的话是「实例里已经有」，不是「已安装」。
    pub installed: bool,
}

impl DetailView {
    pub fn new(project: String, title: String) -> Self {
        DetailView {
            project,
            title,
            detail: None,
            versions: None,
            error: None,
            loader: None,
            game_version: None,
            game_hint: None,
            loader_hint: None,
            hint_target: None,
            toggled: HashMap::new(),
            required: Vec::new(),
            from: None,
            body_open: false,
        }
    }

    /// 从一个前置跳到这一页时，记下来处，好让「返回」回到那一个模组。
    pub fn new_from(project: String, title: String, from: (String, String)) -> Self {
        DetailView {
            from: Some(from),
            ..DetailView::new(project, title)
        }
    }

    /// 详情页换了一份安装目标：版本提示换成新实例的，手选的筛选与分组开合全部放开。
    ///
    /// 手选的筛选比实例提示优先（见 `preferred_game` / `preferred_loader`），
    /// 不清掉的话换了实例推荐还停在旧筛选上，等于没换。置顶哪一版、匹配行
    /// 描边、默认展开哪个版本组都由这几项推出来，所以这里清完它们就跟着变。
    pub fn retarget(
        &mut self,
        target: &str,
        game_hint: Option<String>,
        loader_hint: Option<LoaderKind>,
    ) {
        self.hint_target = Some(target.to_string());
        self.game_hint = game_hint;
        self.loader_hint = loader_hint;
        self.game_version = None;
        self.loader = None;
        self.toggled.clear();
    }

    /// 最新那一版声明了哪些必需前置。
    pub fn required_ids(&self) -> Vec<String> {
        let Some(versions) = self.versions.as_deref() else {
            return Vec::new();
        };
        required_ids(versions)
    }

    /// 前置的名字回来了：按 id 补上，顺手记下实例里有没有。
    ///
    /// `installed` 是目标实例里那些模组的 id / 文件名，匹配不上的就当没装。
    pub fn fill_required(&mut self, hits: Vec<ModHit>, installed: &[String]) {
        let ids = self.required_ids();
        let mut rows = Vec::with_capacity(ids.len());
        for id in ids {
            let hit = hits.iter().find(|hit| hit.id == id);
            let mut names: Vec<String> = vec![id.clone()];
            if let Some(hit) = hit {
                names.push(hit.slug.clone());
                names.push(hit.title.clone());
            }
            let installed = installed
                .iter()
                .any(|have| names.iter().any(|name| same_mod(name, have)));
            rows.push(RequiredMod {
                id,
                slug: hit.map(|hit| hit.slug.clone()).unwrap_or_default(),
                title: hit.map(|hit| hit.title.clone()),
                icon_url: hit.and_then(|hit| hit.icon_url.clone()),
                installed,
            });
        }
        self.required = rows;
    }

    /// 换了安装目标之后，按新实例的 `mods/` 重新标一遍前置的「实例里已经有」。
    ///
    /// 前置名单与顺序不变，只重算每一行的 `installed`（判据同 [`Self::fill_required`]）。
    pub fn refresh_required_installed(&mut self, installed: &[String]) {
        for row in &mut self.required {
            let mut names: Vec<&str> = vec![row.id.as_str(), row.slug.as_str()];
            if let Some(title) = row.title.as_deref() {
                names.push(title);
            }
            row.installed = installed
                .iter()
                .any(|have| names.iter().any(|name| same_mod(name, have)));
        }
    }

    /// 当前筛选下能显示的版本。
    fn visible_versions(&self) -> Vec<&ModVersion> {
        let Some(all) = &self.versions else {
            return Vec::new();
        };
        all.iter()
            .filter(|v| {
                self.loader
                    .is_none_or(|kind| v.loaders.iter().any(|l| l == kind.id()))
            })
            .filter(|v| {
                self.game_version
                    .as_ref()
                    .is_none_or(|gv| v.game_versions.iter().any(|v| v == gv))
            })
            .collect()
    }

    /// 「当前这个版本」指哪个游戏版本。
    ///
    /// 玩家手选的筛选优先——他既然特意切到 1.20.1，就别再拿实例的版本
    /// 去给别的行打标记。
    fn preferred_game(&self) -> Option<&String> {
        self.game_version.as_ref().or(self.game_hint.as_ref())
    }

    /// 这个版本支持不支持 `preferred_game()`。
    fn matches_game(&self, version: &ModVersion) -> bool {
        // 还没选游戏版本时不做限制：这时候置顶的就是最简单的「最新一版」
        self.preferred_game()
            .is_none_or(|gv| version.game_versions.iter().any(|v| v == gv))
    }

    /// 「当前这个版本」指哪个加载器。同理，手选的筛选优先。
    fn preferred_loader(&self) -> Option<LoaderKind> {
        self.loader.or(self.loader_hint)
    }

    /// 这个版本支持不支持 `preferred_loader()`。
    ///
    /// 没有加载器偏好时一律算支持——原版实例本来就不挑加载器，
    /// 这时候要的是「适配这个游戏版本的最新一版」，不管它给谁做的。
    fn matches_loader(&self, version: &ModVersion) -> bool {
        self.preferred_loader()
            .is_none_or(|kind| version.loaders.iter().any(|l| l == kind.id()))
    }

    /// 游戏版本和加载器两头都对得上——「能直接装进这个实例」。
    fn fits(&self, version: &ModVersion) -> bool {
        self.matches_game(version) && self.matches_loader(version)
    }

    /// 置顶那一版。
    ///
    /// 认「能显示出来的版本里，第一条同时适配当前游戏版本和加载器的」：
    /// API 按发布时间倒序给，所以第一条就是最新的一版。不再拿整表第一条
    /// 当最新版——那是「全世界最新」，常常是玩家装不进去的那个游戏版本。
    fn pinned_version(&self) -> Option<&ModVersion> {
        self.visible_versions().into_iter().find(|v| self.fits(v))
    }

    /// 这个分组该不该展开。
    ///
    /// 默认只有「当前实例那个游戏版本」是开的，其余收起来——一个模组动辄
    /// 两百多个版本，全铺开要滚很久才见到别的游戏版本。
    fn group_open(&self, game: &str) -> bool {
        self.toggled
            .get(game)
            .copied()
            .unwrap_or_else(|| self.preferred_game().is_some_and(|gv| gv == game))
    }

    /// 点一下某一组的表头：开一组就把别的组都收起来。
    ///
    /// 一个模组动辄两百多个版本，分成十几个游戏版本组；允许同时开着好几组，
    /// 页面会越滚越长，玩家想看的那个「下一版」被顶到看不见的地方。
    /// 手风琴只留一组：点开新的那一下，旧的那组自己合上。
    ///
    /// `groups` 是这一页上所有分组的名字——只关这些，别的（被筛选滤掉的）
    /// 状态别动，免得玩家放宽筛选之后发现之前那组莫名其妙被关了。
    fn set_group_open(&mut self, game: &str, open: bool, groups: &[String]) {
        if !open {
            self.toggled.insert(game.to_string(), false);
            return;
        }
        for other in groups {
            self.toggled.insert(other.clone(), other == game);
        }
    }

    /// 把能显示的版本拆成「置顶的一个最新版」+「按游戏版本分组」。
    ///
    /// 置顶只留一个：作者最新那一版，且必须在当前筛选下可见（不然
    /// 「最新版」会跑到筛选外面去）。它不计入任何分组，避免同一版出现两次。
    fn grouped_versions(&self) -> (Option<&ModVersion>, Vec<VersionGroup<'_>>) {
        let pinned = self.pinned_version();
        let mut groups: Vec<VersionGroup> = Vec::new();
        for version in self.visible_versions() {
            if pinned.is_some_and(|p| p.id == version.id) {
                continue;
            }
            // 分组的键取第一个游戏版本：Modrinth 的列表就是「按最先声明的排」，
            // 拿它分组和玩家在网页上看到的目录一致。
            let game = version
                .game_versions
                .first()
                .cloned()
                .unwrap_or_else(|| "未知版本".to_string());
            match groups.iter_mut().find(|g| g.game == game) {
                Some(group) => group.versions.push(version),
                None => groups.push(VersionGroup {
                    game,
                    versions: vec![version],
                }),
            }
        }
        // 新版在前；组内保持 API 的发布时间倒序（没有重排）
        groups.sort_by_key(|g| std::cmp::Reverse(version_key(&g.game)));
        (pinned, groups)
    }
}

/// 一个游戏版本下的所有版本。
struct VersionGroup<'a> {
    game: String,
    versions: Vec<&'a ModVersion>,
}

impl Default for State {
    fn default() -> Self {
        State {
            open: false,
            kind: ProjectKind::Mod,
            query: String::new(),
            searching: None,
            searched: None,
            category: 0,
            loader: None,
            game_version: None,
            version_typing: false,
            version_input: String::new(),
            version_focus: false,
            sort: Sort::Relevance,
            hits: Vec::new(),
            total: 0,
            offset: 0,
            page_size: DEFAULT_PAGE,
            loading: false,
            error: None,
            target: None,
            world: None,
            synced_home: None,
            pinned_target: None,
            came_from: None,
            notice: None,
            icons: icons::Cache::default(),
            detail: None,
            reveal_at: None,
            scroll_top: None,
            loading_at: None,
            detail_head_at: None,
        }
    }
}

impl State {
    /// 第一次进这一页要不要自动搜一次。
    /// 当前筛选的一句话写法，给操作日志用。
    pub fn filter_text(&self) -> String {
        let table = self.kind.categories();
        let category = table
            .get(self.category)
            .map(|(_, label)| *label)
            .unwrap_or("全部分类");
        let mut text = format!(
            "{} / 「{}」/ {} / {}",
            self.kind.label(),
            if self.query.trim().is_empty() {
                "（空关键词）"
            } else {
                self.query.trim()
            },
            category,
            self.game_version.as_deref().unwrap_or("全部版本")
        );
        // 只有模组有加载器这一维，资源包 / 光影包的日志里不该出现「全部加载器」
        if self.kind.has_loader() {
            let loader = self
                .loader
                .map(|l| l.label().to_string())
                .unwrap_or_else(|| "全部加载器".to_string());
            text.push_str(" / ");
            text.push_str(&loader);
        }
        text.push_str(" / 按");
        text.push_str(self.sort.label());
        text
    }

    /// 换一类东西看：清掉上一类的分类下标与结果，等界面去重搜。
    pub fn switch_kind(&mut self, kind: ProjectKind) {
        if self.kind == kind {
            return;
        }
        self.kind = kind;
        self.category = 0;
        // 加载器只对模组有意义，切走就清掉，免得回来时还挂着上次的条件
        if !kind.has_loader() {
            self.loader = None;
        }
        self.hits.clear();
        self.total = 0;
        self.offset = 0;
        self.detail = None;
        self.error = None;
        self.notice = None;
        self.searched = None;
        self.scroll_top = None;
    }

    /// 这一页的筛选条件里有没有能退回默认的。
    ///
    /// 排序不算：那是「怎么读这一列」，不是「读哪些」。清空时把它也重置，
    /// 玩家每清一次都得重新挑一遍排序，反而更烦。加载器只对模组有意义，
    /// 别的类别上它恒为 None，不必单独判断。
    pub fn has_filters(&self) -> bool {
        !self.query.trim().is_empty()
            || self.category != 0
            || self.game_version.is_some()
            || (self.kind.has_loader() && self.loader.is_some())
    }

    /// 清空筛选：关键词、分类、版本、加载器一次退回默认，排序留着。
    pub fn clear_filters(&mut self) {
        self.query.clear();
        self.category = 0;
        self.game_version = None;
        self.loader = None;
        // 版本那一格可能正换成输入框：不清这个标志，清空后它还开着，
        // 框里留着刚被清掉的旧值。
        self.version_typing = false;
    }

    pub fn needs_fetch(&self) -> bool {
        self.open
            && !self.loading
            && self.hits.is_empty()
            && self.error.is_none()
            && self.searched != Some(self.kind)
    }

    /// 这一页实际要多少条。
    ///
    /// 兜住两种情况：`page_size` 没在候选表里（旧状态或手改的配置），
    /// 以及超过 Modrinth 单次 100 条的上限。
    pub fn page_limit(&self) -> usize {
        if PAGE_CHOICES.contains(&self.page_size) {
            self.page_size
        } else {
            DEFAULT_PAGE
        }
    }

    /// 按当前条件拼出搜索请求。
    pub fn query_spec(&self) -> aicraft_core::modrinth::SearchQuery {
        let table = self.kind.categories();
        aicraft_core::modrinth::SearchQuery {
            kind: self.kind,
            query: self.query.clone(),
            game_version: self.game_version.clone(),
            loader: self.loader,
            category: Some(
                table
                    .get(self.category)
                    .map(|(id, _)| (*id).to_string())
                    .unwrap_or_default(),
            ),
            sort: Some(self.sort),
            offset: self.offset,
            limit: self.page_limit(),
        }
    }

    /// 选中一个实例。
    ///
    /// `preferred` 是主页上当前选中的那个版本，安装目标默认跟着它走：
    /// 主页换了版本，这里也跟着换 —— 玩家刚在主页点开哪个版本，多半就是
    /// 想往哪个里面装东西。
    ///
    /// 主页没换的时候，玩家在下拉里自己挑的那个要留着；只有它被删掉了
    /// 才回退。主页那个版本没装成实例（或者压根没有实例）时，退回列表里的
    /// 第一个。
    pub fn pick_target(&mut self, instances: &[String], preferred: Option<&str>) {
        // 钉住的目标优先：那一份实例还在，就一直装它，不看主页选的是谁。
        if let Some(pinned) = self.pinned_target.clone() {
            if instances.iter().any(|name| name == &pinned) {
                self.target = Some(pinned);
                self.synced_home = preferred.map(str::to_string);
                return;
            }
            // 那一份被删掉了：钉子作废，退回跟主页走。
            self.pinned_target = None;
            // 来路跟着一起作废：那一份实例已经不在盘上了，
            // 返回键再指着它的管理页只会打开一个空目录。
            self.came_from = None;
        }
        let home_changed = self.synced_home.as_deref() != preferred;
        if home_changed {
            self.synced_home = preferred.map(str::to_string);
            self.target = preferred
                .filter(|name| instances.iter().any(|i| i == name))
                .map(str::to_string)
                .or_else(|| instances.first().cloned());
            return;
        }
        let valid = self
            .target
            .as_deref()
            .is_some_and(|t| instances.iter().any(|i| i == t));
        if !valid {
            self.target = instances.first().cloned();
        }
    }

    /// 详情页里把安装目标换成另一份实例。
    ///
    /// 钉住新目标（之后主页换版本也不会把它带走），存档清空让
    /// `pick_world` 按新实例重新挑；`came_from` 是侧栏返回键的来路，
    /// 不动它。不触发重新搜索——详情数据与装到哪一份实例无关。
    pub fn choose_target(&mut self, instance: &str) {
        self.target = Some(instance.to_string());
        self.pinned_target = Some(instance.to_string());
        self.world = None;
    }

    /// 从管理页过来：装到哪一份、筛哪个游戏版本和加载器，一次全定好。
    ///
    /// 换类别走的是 `switch_kind`，它会清掉上一轮的结果、分类和加载器条件，
    /// 所以钉完目标之后必须重新问一次「要不要搜」，别指望上一页的列表还在。
    pub fn aim_at_instance(
        &mut self,
        instance: &str,
        game_version: &str,
        loader: Option<LoaderKind>,
    ) {
        self.open = true;
        self.switch_kind(ProjectKind::Mod);
        // 目标直接钉死：从哪一份实例点进来，就装回哪一份去。
        self.pinned_target = Some(instance.to_string());
        // 顺手记一笔来路：侧栏那行返回键要据此回到这一份实例的管理页。
        self.came_from = Some(instance.to_string());
        self.target = Some(instance.to_string());
        // 版本与加载器按这一份实例设好。`game_version` 认不出来时（清单
        // 读不出、id 也不是版本号）宁可留空让玩家自己挑，也别筛一个假的。
        let game_version = game_version.trim();
        self.game_version = if game_version.is_empty() {
            None
        } else {
            Some(game_version.to_string())
        };
        self.loader = loader;
        // 换了条件就是新的一轮：上一轮的结果和「搜过没有」都不再作数，
        // 留着旧结果的话玩家会以为这些就是按新条件筛出来的。
        self.hits.clear();
        self.total = 0;
        self.searched = None;
        self.offset = 0;
        self.detail = None;
        self.scroll_top = None;
    }

    /// 侧栏顶上那行返回键该写什么（`None` = 没有来路，照旧回首页）。
    ///
    /// 只写「管理页」不写实例名：侧栏宽 146px，`26.3-Fabric 的管理页` 这种
    /// 十一个字加四个汉字的写法会顶出面板。是哪一份实例，页头那行
    /// 「安装到 …」和回去之后管理页自己的抬头都说得清。
    pub fn back_hint(&self) -> Option<String> {
        self.came_from.as_ref().map(|_| "管理页".to_string())
    }
}

impl State {
    /// 详情页开着时，让版本提示（游戏版本 + 加载器）跟上当前安装目标。
    ///
    /// 只在 `hint_target` 与 `target` 不一致时读盘重算；认不出版本也记下
    /// 「这份提示属于哪个实例」，不会每帧重复读盘。换了实例就把详情页里
    /// 手选的筛选与分组开合清掉，推荐才会跟着新实例走。
    pub fn sync_detail_hints(&mut self, game_dir: &std::path::Path) {
        let Some(target) = self.target.clone() else {
            // 一份实例都没有了：旧提示不再属于任何人，清一次，让推荐退成
            // 「第一条可见版本」。只清有旧提示的情况，之后玩家手选的筛选
            // 不会被每帧清掉。
            if let Some(detail) = self.detail.as_mut()
                && (detail.hint_target.is_some()
                    || detail.game_hint.is_some()
                    || detail.loader_hint.is_some())
            {
                detail.hint_target = None;
                detail.game_hint = None;
                detail.loader_hint = None;
                detail.game_version = None;
                detail.loader = None;
                detail.toggled.clear();
            }
            return;
        };
        let kind = self.kind;
        let Some(detail) = self.detail.as_mut() else {
            return;
        };
        if detail.hint_target.as_deref() == Some(target.as_str()) {
            return;
        }
        let game_hint = aicraft_core::install::instance_game_version(game_dir, &target);
        // 置顶要「游戏版本 + 加载器」都对得上：Fabric 实例别把 Forge 版
        // 顶到最上面。原版实例没有加载器，留 `None` 让 `matches_loader`
        // 一视同仁。资源包与光影包不挂加载器，留 `None`，不然会把所有
        // 版本都筛掉，一条也置顶不了。
        let loader_hint = if kind.has_loader() {
            aicraft_core::loader::detect_installed(game_dir, &target).map(|(kind, _)| kind)
        } else {
            None
        };
        detail.retarget(&target, game_hint, loader_hint);
    }

    /// 让选中的存档跟着实际存在的存档走。
    ///
    /// 存档不像实例那样有「主页选中的那个」可以跟，所以只在它不存在了
    /// 的时候退回第一个；玩家手挑的那个只要还在就留着。
    pub fn pick_world(&mut self, worlds: &[String]) {
        let valid = self
            .world
            .as_deref()
            .is_some_and(|w| worlds.iter().any(|i| i == w));
        if !valid {
            self.world = worlds.first().cloned();
        }
    }
}

/// 搜索框里那句灰字提示。
///
/// 只有模组能兑现「中英文都行」：别的类别原样把 query 发出去，中文写进去
/// 只会得到空列表（对照表收的全是模组名，见 `aicraft_core::modzh`）。
/// 提示语在这儿写死一句大话，比在四个页面上各说一遍「暂不支持中文」要诚实。
fn search_hint(kind: ProjectKind) -> String {
    if kind == ProjectKind::Mod {
        "支持中英文搜索".to_string()
    } else {
        format!("搜索{}…", kind.unit())
    }
}

/// 玩家在这一页表达的动作。
pub enum Action {
    /// 按当前条件重新搜（换筛选、翻页、点刷新都走它）
    Search(ProjectKind),
    /// 进详情页：`(project_id, 标题)`
    OpenDetail(String, String),
    /// 退出详情页，回到搜索结果
    CloseDetail,
    /// 从某个前置退回原来那个模组的详情页：`(project_id, 标题)`
    BackDetail(String, String),
    /// 详情页断连之后点刷新：`(project_id, 标题, 来处)` 原样再开一次
    RetryDetail(String, String, Option<(String, String)>),
    /// 装详情页里选中的那一版（模组 / 资源包 / 光影包）。
    /// 第二个字段是落盘时加在文件名前面的中文名，只有模组才有
    InstallFile(ModFile, Option<String>),
    /// 把详情页里选中的那个数据包装进当前存档
    InstallDatapack(ModFile),
    /// 下载详情页里选中的那一版整合包，下完交给导入流程
    DownloadPack(ModFile),
    /// 详情页里把安装目标换成另一份实例：`(实例名)`
    PickTarget(String),
    /// 用浏览器打开一个链接
    OpenUrl(String),
}

impl Action {
    /// 给操作日志用的一句话。
    ///
    /// 搜索**不**把整串筛选条件拼进来：那串 URL 参数又长又难读，不如让
    /// 筛选本身各记一条（`resources::page` 里变更加了 `detail`）。
    pub fn describe(&self) -> String {
        match self {
            Action::Search(kind) => format!("资源下载：搜索{}", kind.unit()),
            Action::OpenDetail(_, title) => format!("资源下载：打开「{}」的详情", title),
            Action::CloseDetail => "资源下载：返回搜索结果".to_string(),
            Action::BackDetail(_, title) => format!("资源下载：返回「{}」的详情", title),
            Action::RetryDetail(_, title, _) => format!("资源下载：重新打开「{}」的详情", title),
            Action::InstallFile(file, _) => format!("资源下载：下载 {}", file.filename),
            Action::InstallDatapack(file) => format!("资源下载：下载数据包 {}", file.filename),
            Action::DownloadPack(file) => format!("资源下载：下载整合包 {}", file.filename),
            Action::PickTarget(name) => format!("资源下载：安装目标改为 {}", name),
            Action::OpenUrl(url) => format!("资源下载：打开链接 {}", url),
        }
    }
}

/// 这一页要用到的两份「装到哪儿」清单。
///
/// 摊成两个参数时 `page` 会数到八个，读起来一串 `&[String]` 分不清谁是谁；
/// 收进一个结构体，调用处也顺带能看清各自是什么。
pub struct Targets<'a> {
    /// 当前游戏目录里已经装好的实例名
    pub instances: &'a [String],
    /// 安装目标那个实例下的存档名（数据包要挑一个才放得进去）
    pub worlds: &'a [String],
    /// 官方清单（「下载版本」页拉的那一份）。
    ///
    /// 版本筛选要列**官方全部正式版**，不是「本机装过的那几个」：玩家
    /// 想给还没装的版本挑模组，是很正当的用法。清单还没到就退回本机
    /// 装过的那些，下拉不至于空着。
    pub releases: &'a [crate::versions::Entry],
}

/// 一行里的一组「灰标签 + 下拉」。
///
/// 宽度是**算好的定值**，不是「剩下多少给多少」：外面那一行要能正确换行，
/// 就得知道每一组真正要多宽（见第二行上面的注释）。
fn group<R>(ui: &mut egui::Ui, width: f32, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let height = ui.spacing().interact_size.y.max(28.0);
    ui.allocate_ui_with_layout(
        Vec2::new(width, height),
        egui::Layout::left_to_right(egui::Align::Center),
        add,
    )
    .inner
}

/// 量一个灰标签要多宽 —— 和 `ui.label(RichText::new(text).size(11.5))` 画出来的
/// 那一块一样宽，用来提前算出整组的宽度。
fn tag_width(ui: &egui::Ui, text: &str) -> f32 {
    ui.painter()
        .layout_no_wrap(
            text.to_owned(),
            FontId::proportional(11.5),
            theme::TEXT_WEAK,
        )
        .size()
        .x
}

/// 画整页。
///
/// `instances` 是当前游戏目录里已经装好的实例名，用来选装到哪儿；
/// `preferred` 是主页当前选中的版本，第一次进来时默认装到它里面；
/// `busy` 是全局忙碌提示（正在装模组时它会说「正在装 xxx」）。
pub fn page(
    ui: &mut egui::Ui,
    state: &mut State,
    targets: Targets<'_>,
    preferred: Option<&str>,
    busy: Option<&str>,
    animate: bool,
    // 页头动画已经跑了多久（秒）；None = 早就播完，或者动画关着。
    //
    // 和 `target` 那三个参数一样，时间由 `main.rs` 拿着
    // （`head_drop_at` 是 App 上的一份），这里只把它折成落位的进度。
    head: Option<f32>,
) -> Option<Action> {
    let Targets {
        instances,
        worlds,
        releases,
    } = targets;
    state.pick_target(instances, preferred);
    if state.kind.installs_into_world() {
        state.pick_world(worlds);
    }
    let mut action = None;
    let mut dirty = false;

    // 详情页是一个「子页」而不是浮层：它要放长简介和几十个版本，
    // 用弹窗会挤，用整页替换反而干净——反正返回按钮就在左上角。
    if state.detail.is_some() {
        return detail_page(ui, state, instances, worlds, releases, busy, animate);
    }

    // ---- 页头：标题行 + 第一行筛选 + 第二行筛选 ----
    //
    // 这三行以前直接画在页面底色上，看着像浮在结果外面的三行字，和底下那一列
    // 结果卡片不成一整块。包进同一张卡片后，「开头」和「结果」属于同一页；
    // 卡片自带一圈 16px 内边距，三行的右边缘于是和结果卡片的正文对得上。
    theme::card_drop(ui, theme::drop_progress(head), |ui| {
        // ---- 标题行 ----
        ui.horizontal(|ui| {
            ui.label(RichText::new(state.kind.label()).size(17.0).strong());
            ui.add_space(4.0);
            if theme::refresh_button(ui, !state.loading && busy.is_none())
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                state.offset = 0;
                action = Some(Action::Search(state.kind));
            }
            ui.add_space(6.0);
            // 装到哪儿：这里只**写**出来，不给改。
            //
            // 实例本来就跟着主页选中的版本自动走（从管理页点「下载模组」过来时
            // 会钉住那一份），存档则跟着实际存在的存档走（`pick_world`）；
            // 想换地方，进详情页改 —— 那里两个下拉都在（`detail_filters`）。
            // 列表页以前也各摆一颗，和详情页重复，撤掉之后这一行清爽了。
            if state.kind.installs_into_instance() {
                let target = state
                    .target
                    .as_ref()
                    .map(|name| format!("安装到 {name}"))
                    .unwrap_or_else(|| "暂无可用实例".to_string());
                let text = match state.world.as_ref().filter(|_| state.kind.installs_into_world()) {
                    Some(world) => format!("{target} / 存档 {world}"),
                    None => target,
                };
                ui.label(RichText::new(text).size(11.0).color(theme::TEXT_FAINT));
                ui.add_space(6.0);
            }
            // 进度不挂在标题行上：这一行只说「现在看的是哪一类」，
            // 转圈和那句「正在获取…」挪到结果列表还没出现的那块空地去了
            // （见下面结果列表里的空态）。
            if let Some((text, ok)) = &state.notice {
                ui.label(RichText::new(text).size(11.0).color(if *ok {
                    theme::accent_strong()
                } else {
                    theme::DANGER
                }));
            }
            // 这里不再报「共多少个」：页脚已经用「第 1–20 条」说清了范围，
            // 标题行留给标题本身，两处都报总数反而显得吵。
            //
            // 清空筛选钉在标题行右端：塞进下面那行筛选里会出事 —— 数据包那一类
            // 多一个「存档」下拉，分类吃掉剩下的宽度之后，行尾正好差几像素，
            // 这颗键就整颗掉到第二行、孤零零地贴在左边。标题行永远是单行，
            // 右端也永远有位置。
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::small_ghost_button(ui, "清空筛选", state.has_filters(), 88.0).clicked()
                {
                    state.clear_filters();
                    dirty = true;
                }
            });
        });
        ui.add_space(10.0);

        // ---- 第一行：关键词 + 加载器 ----
        //
        // 分类挪到了下一行：它和「安装到 / 版本」一样是「把范围收窄」的条件，
        // 跟关键词排在一起只会把输入框挤窄，而这一行右边还要放加载器。
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // 加载器只对模组有意义：资源包和光影包在 Modrinth 上挂的是
                // 「谁能读它」（minecraft / iris / optifine），不是加载器。
                if state.kind.has_loader() {
                    let loader_label = state
                        .loader
                        .map(|l| l.label().to_string())
                        .unwrap_or_else(|| "全部加载器".to_string());
                    let combo = theme::combo_centered(
                        ui,
                        "res-loader",
                        RichText::new(loader_label).size(12.0),
                        112.0,
                        |ui| {
                            if theme::combo_value(ui, &mut state.loader, None, "全部加载器")
                                .changed()
                            {
                                dirty = true;
                            }
                            for kind in LoaderKind::ALL {
                                if theme::combo_value(
                                    ui,
                                    &mut state.loader,
                                    Some(kind),
                                    kind.label(),
                                )
                                .changed()
                                {
                                    dirty = true;
                                }
                            }
                        },
                    );
                    theme::hand(combo);
                }

                // 搜索键摆在输入框右边（这里是 right_to_left，后加的排在更左边，
                // 所以它得**先**加，输入框才能占掉剩下那块宽度）。
                if theme::small_primary_button(ui, "搜索", !state.loading && busy.is_none(), 64.0)
                    .clicked()
                {
                    state.offset = 0;
                    action = Some(Action::Search(state.kind));
                }

                let mut resp = ui.add(
                    egui::TextEdit::singleline(&mut state.query)
                        .hint_text(search_hint(state.kind))
                        .desired_width(ui.available_width().max(150.0)),
                );
                theme::input_menu(&mut resp, &mut state.query, false);
                if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    state.offset = 0;
                    action = Some(Action::Search(state.kind));
                }
            });
        });
        ui.add_space(8.0);

        // ---- 第二行：版本 + 排序 + 分类 + 清空筛选 ----
        //
        // 分类从第一行挪到这里：它和「版本 / 排序」一样是「把范围收窄」，
        // 排成一行读着顺；第一行就腾出来给关键词和加载器，输入框才够宽。
        //
        // 「清空筛选」不在这行里 —— 它挂在上面标题行的右端（见那里的注释）。
        //
        // 外面这层是**会换行**的横排：窗口最窄允许 720，四组一行装不下时让最后一组
        // 整个掉到下一行，而不是被挤出右边界、干脆看不见。
        // 每一组「灰标签 + 下拉」都用 `group()` 包成**定宽**的一块 ——
        // 不包的话换行可能正好落在标签和它的下拉中间，看着像两个不相干的东西。
        // 右沿必须在**进 `horizontal_wrapped` 之前**量好：会换行的那层布局里，
        // `max_rect()` 记的是整行摊开后的框，量到的是卡片外面去；拿它算「还剩
        // 多少」会把「分类」那组的宽度算大，于是它自己把自己挤到第二行。
        let row_right = ui.cursor().min.x + ui.available_size_before_wrap().x;
        ui.horizontal_wrapped(|ui| {
            // 这一行要真的能换行，靠的是每组**自己报出宽度**。
            //
            // egui 0.37 里 `ui.horizontal(...)` 报给会换行的父布局的宽度，永远是
            // 「这一行还剩多宽」（`horizontal_with_main_wrap_dyn` 拿
            // `available_size_before_wrap().x` 当 initial_size）；父布局再拿「剩下的」
            // 和「剩下的」比，`Layout::next_frame` 里那句
            // `available_size.x < child_size.x` 永远不成立，于是最后一组被推出
            // 右边界、整组剪没（720 宽时「分类」只剩半个字）。给每组一个算好的
            // 定宽之后，这个比较才真的会成立，超出的那一组整组掉到下一行。
            let tag_gap = ui.spacing().item_spacing.x + 2.0;
            let right = row_right;

            // 「安装到哪个实例」「存档」两组都已经撤掉了：它们和详情页的
            // `detail_filters` 重复，而那里本来就是「装之前再确认一次」的地方。
            // 列表页只负责说清「现在装进哪儿」（标题行那句），改地方进详情页。
            //
            // 数据包也只对某一个存档生效 —— 那个存档由 `pick_world` 自动跟着
            // 实际存在的存档走，默认第一个，玩家在详情页挑过的会一直留着。

            // 组与组之间不另加空格：外层这一行本来就有全局 9px 的
            // `item_spacing.x`，再补 12 会比别处松，最后那一组也会被推出右边界。
            let group_w = tag_width(ui, "版本") + tag_gap + 112.0;
            group(ui, group_w, |ui| {
                ui.label(RichText::new("版本").size(11.5).color(theme::TEXT_WEAK));
                ui.add_space(2.0);
                // 改字的时候整颗按钮换成输入框，而不是把输入框塞进下拉浮层里：
                // 那个浮层是「点一下就收」的（`theme::combo_impl` 里任何一次
                // 点击都算收），点进框里那一瞬间它就没了，一个字都打不进去。
                // 换掉按钮还能让这一组的宽度、位置一点不动。
                if state.version_typing {
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut state.version_input)
                            .hint_text("如 1.20.1")
                            .font(egui::FontId::proportional(12.0))
                            .desired_width(112.0),
                    );
                    // 换过来的第一帧光标就该在框里，不然玩家还得再点一下。
                    let just_focused = std::mem::take(&mut state.version_focus);
                    if just_focused {
                        resp.request_focus();
                    }
                    // 回车或点到别处就算数：这里没有「确定」键，多一颗按键
                    // 只会把这一排挤歪。
                    //
                    // 点外面那一条要排除「刚换过来」的这一帧：`request_focus` 下一帧
                    // 才生效，这一帧框还没焦点、点外面又还是同一次点击，不排除的话
                    // 输入框会当场关掉，一个字都打不进去。
                    let clicked_out = !just_focused
                        && !resp.has_focus()
                        && !resp.contains_pointer()
                        && ui.input(|i| i.pointer.any_click());
                    let done = resp.lost_focus()
                        || clicked_out
                        || (resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                    if done {
                        let typed = state.version_input.trim().to_string();
                        let next = if typed.is_empty() { None } else { Some(typed) };
                        state.version_typing = false;
                        // 值没变就别重搜：只是点进框里看了看又点出去，
                        // 不该把列表滚回第一页、再白等一次请求。
                        if next != state.game_version {
                            state.game_version = next;
                            dirty = true;
                        }
                    }
                    return;
                }
                let version_label = state
                    .game_version
                    .clone()
                    .unwrap_or_else(|| "全部版本".to_string());
                let mut picked_version = state.game_version.clone();
                // 整颗按钮切成两半：右端那截（箭头连同它左边那道缝）摊开菜单，
                // 左边那截直接换成输入框。菜单里原先有一项「自己输入…」，可玩家
                // 得先展开、再在一长串版本号里找到它 —— 点框上就改字只要一下。
                let hit = theme::combo_split(
                    ui,
                    "res-version",
                    RichText::new(version_label).size(12.0),
                    112.0,
                    |ui| {
                        theme::combo_value(ui, &mut picked_version, None, "全部版本");
                        for version in official_versions(releases, instances) {
                            theme::combo_value(
                                ui,
                                &mut picked_version,
                                Some(version.clone()),
                                &version,
                            );
                        }
                    },
                );
                let typing = theme::hand(hit.text).clicked();
                theme::hand(hit.arrow);
                if typing {
                    // 输入框带着当前的值起步：想改一位数字，不用从头再打一遍。
                    state.version_typing = true;
                    state.version_focus = true;
                    state.version_input = state.game_version.clone().unwrap_or_default();
                } else if picked_version != state.game_version {
                    state.game_version = picked_version;
                    dirty = true;
                }
            });

            let group_w = tag_width(ui, "排序") + tag_gap + 104.0;
            group(ui, group_w, |ui| {
                ui.label(RichText::new("排序").size(11.5).color(theme::TEXT_WEAK));
                ui.add_space(2.0);
                let combo = theme::combo_centered(
                    ui,
                    "res-sort",
                    RichText::new(state.sort.label()).size(12.0),
                    104.0,
                    |ui| {
                        for sort in Sort::ALL {
                            if theme::combo_value(ui, &mut state.sort, sort, sort.label()).changed()
                            {
                                dirty = true;
                            }
                        }
                    },
                );
                theme::hand(combo);
            });

            // 「分类」吃掉剩下的那截，但右端要给「清空筛选」留出一格 ——
            // 那颗键钉在行尾，于是分类框的右沿、上一行的加载器、下面的卡片
            // 仍然落在同一条线上。窗口太窄、剩下的还不够 120 时整组掉到下一行，
            // 而不是被右边界剪掉半截。
            let cat_w = tag_width(ui, "分类") + tag_gap;
            let room = right - ui.cursor().min.x;
            let group_w = if room >= cat_w + 120.0 {
                room
            } else {
                cat_w + 120.0
            };
            group(ui, group_w, |ui| {
                ui.label(RichText::new("分类").size(11.5).color(theme::TEXT_WEAK));
                ui.add_space(2.0);
                let table = state.kind.categories();
                let category_label = table
                    .get(state.category)
                    .map(|(_, label)| *label)
                    .unwrap_or("全部分类");
                let mut picked = state.category;
                // 分类名比版本号长，给到 120 才不会被截成「全部…」；
                // 再窄就掉到下一行去（上面那个 `room` 判断）。
                let fill = (group_w - cat_w).max(120.0);
                let combo = theme::combo_centered(
                    ui,
                    "res-category",
                    RichText::new(category_label).size(12.0),
                    fill,
                    |ui| {
                        for (i, (_, label)) in table.iter().enumerate() {
                            theme::combo_value(ui, &mut picked, i, label);
                        }
                    },
                );
                theme::hand(combo);
                if picked != state.category {
                    state.category = picked;
                    dirty = true;
                }
            });

        });
    });
    ui.add_space(10.0);

    if dirty {
        // 换了筛选条件就回第一页：停在 offset=200 的一页空白列表上
        // 会让人以为「没结果」，其实是条件变了。
        aicraft_core::audit::detail(format!("资源下载：筛选改为 {}", state.filter_text()));
        state.offset = 0;
        action = Some(Action::Search(state.kind));
    }

    // ---- 结果列表 ----
    // 翻页条**按底边锚定**，不是「拿可用高度减去几个常量」。
    //
    // 减法那版对不上账：`available_height()` 与面板真正能画的底边之间还差着
    // 一点（内边距、滚动区自己的留白），扣出来的数偏大，条子底边就被裁掉
    // 几个像素。改成先量出整块可用区域，把条子钉在它的底边、列表吃剩下的，
    // 这样无论内边距怎么改都不会再压出去。
    let area = ui.available_rect_before_wrap();
    let pager_rect = egui::Rect::from_min_max(
        egui::pos2(area.left(), area.bottom() - PAGER_H),
        area.max,
    );
    let list_height = (pager_rect.top() - PAGER_GAP - area.top()).max(120.0);
    // 逐行进场的当前时刻；None 表示这一批早就进场完了，逐行走普通画法。
    //
    // 这里不给延迟：结果是从网上一批批取回来的，到达时刻本来就不定；
    // 再往后压一截，每次改筛选都要多等一次，划不来。
    let reveal = theme::row_reveal_elapsed(&mut state.reveal_at, animate, ui.ctx(), 0.0);
    theme::scroll_outside(ui);
    let mut area = egui::ScrollArea::vertical()
        .id_salt("resources-list")
        .auto_shrink([false, false])
        .max_height(list_height);
    // 「返回顶部」的动画（或关掉动画时的一跳）：每帧按 egui 时钟算这一帧
    // 该钉的偏移。只借 egui 的显式偏移，页码与数据都不动。
    let now = ui.ctx().input(|i| i.time);
    let mut pin_offset = None;
    if let Some(anim) = state.scroll_top {
        // 动画期间用户主动滚轮或按住拖动：把控制权还回去，取消回顶，
        // 不和用户抢滚动。
        let user_scrolling = ui.ctx().input(|i| {
            i.smooth_scroll_delta != egui::Vec2::ZERO || i.pointer.any_down()
        });
        if user_scrolling {
            state.scroll_top = None;
        } else {
            let elapsed = (now - anim.started).max(0.0) as f32;
            if elapsed >= anim.duration {
                pin_offset = Some(0.0);
                state.scroll_top = None;
            } else {
                pin_offset = Some(scroll_top_offset(anim.from, anim.duration, elapsed));
                ui.ctx().request_repaint();
            }
        }
    }
    if let Some(offset) = pin_offset {
        area = area.vertical_scroll_offset(offset);
    }
    let list_out = area.show(ui, |ui| {
        if let Some(error) = &state.error {
            theme::card().show(ui, |ui| {
                ui.label(RichText::new(error).size(12.0).color(theme::DANGER));
            });
            return;
        }
        if state.hits.is_empty() {
            if state.loading {
                // 第一批结果还没回来，那一列结果卡片还没长出来：先在这儿垫一张
                // 空卡，转圈和这句话落在卡上。直接画在壁纸上的话，浅灰字压着
                // 草地，看着像没画上去。
                //
                // 这张卡不铺满整行：它只是个「等一下」的占位，铺满会让人以为
                // 那一整块已经是结果了。做成一张正方形的小卡居中，转圈和提示
                // 都落在正中间，像一句话停在列表该出现的位置上。
                let avail = ui.available_width();
                let side = avail.min(LOADING_CARD_SIDE);
                // 卡片自带上下各 14、左右各 16 的内边距，外加 1pt 描边；
                // 想让外面看起来是正方形，内容尺寸要把这些扣掉。
                let inner_w = (side - 34.0).max(0.0);
                let inner_h = (side - 30.0).max(0.0);
                // 进场：从下面一点升上来，同时淡入。
                //
                // 时间戳跟着这张卡出现那一刻走（`loading_at`），不是跟着页头：
                // 玩家改一次筛选、翻一页，这张卡都会重新长出来一次，
                // 每次都要有那一下，而不是只有第一次进页时动一动。
                let progress =
                    theme::card_in_progress(&mut state.loading_at, animate, ui.ctx());
                // 竖着也居中：结果卡片还没长出来，这块地方是空的，
                // 卡贴在顶上会像是「上面漏了一条」，停在正中才像一句占位的话。
                let room_h = ui.available_height();
                ui.add_space(((room_h - side) * 0.5).max(2.0));
                ui.horizontal(|ui| {
                    ui.add_space((avail - side).max(0.0) * 0.5);
                    theme::card_in(ui, progress, |ui| {
                        theme::card().show(ui, |ui| {
                            // 尺寸要定死，不能让内容自己撑：卡里的字只有一行，
                            // 撑出来的高度和宽度对不上，看着就是一条横躺的方块。
                            // set_min_size 同时钉住宽和高，方卡才真是方的。
                            ui.set_min_size(Vec2::new(inner_w, inner_h));
                            ui.allocate_ui_with_layout(
                                Vec2::new(inner_w, inner_h),
                                egui::Layout::top_down(egui::Align::Center),
                                |ui| {
                                    // 上面留白和下面留白一样多，这一小块才在方卡里居中。
                                    ui.add_space(((inner_h - LOADING_BLOCK_H) * 0.5).max(0.0));
                                    // 转圈跟着卡片一起收小：18 在 176 见方的卡里
                                    // 刚好是「一小枚」，再大就像在卡中间开了个洞。
                                    ui.add(
                                        egui::Spinner::new()
                                            .size(18.0)
                                            .color(theme::accent_fill()),
                                    );
                                    ui.add_space(5.0);
                                    ui.label(
                                        RichText::new(format!(
                                            "正在获取{}列表…",
                                            state.kind.unit()
                                        ))
                                        .size(12.0)
                                        .color(theme::TEXT_WEAK),
                                    );
                                },
                            );
                        });
                    });
                });
            } else {
                ui.add_space(40.0);
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new(format!("未找到符合条件的{}", state.kind.unit()))
                            .size(12.5)
                            .color(theme::TEXT_WEAK),
                    );
                    ui.add_space(4.0);
                    let hint = if state.kind.has_loader() {
                        "请更换关键词，或放宽版本 / 加载器筛选"
                    } else {
                        "请更换关键词，或放宽版本筛选"
                    };
                    ui.label(RichText::new(hint).size(11.0).color(theme::TEXT_FAINT));
                });
            }
            return;
        }
        ui.spacing_mut().item_spacing.y = 6.0;
        // 分开借两个字段：`hits` 只读，`icons` 要可变（缺图时登记请求）。
        let (hits, icons) = (&state.hits, &mut state.icons);
        for (index, hit) in hits.iter().enumerate() {
            let opened = theme::reveal_row(ui, index, reveal, |ui| row(ui, hit, icons));
            if opened {
                action = Some(Action::OpenDetail(hit.id.clone(), hit.title.clone()));
            }
        }
    });
    theme::fade_scrolled(ui, &list_out);
    // 「返回顶部」的可用态跟着这一帧滚动区回报的实际偏移走。
    let top_ready = back_to_top_ready(list_out.state.clamped_offset().y);

    // ---- 翻页 ----
    //
    // 底板只垫**左边那一组**（「第 1–20 条 / 每页 / 20」），不铺满整行。
    // 右边两颗翻页键自己就有白底，再垫一条长底板只会让整行看着像一根横杠，
    // 把版面切出一道与内容无关的线。
    ui.allocate_rect(pager_rect, egui::Sense::hover());
    let mut bar = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(pager_rect.shrink2(egui::vec2(10.0, 0.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    bar.set_clip_rect(pager_rect);
    {
        let ui = &mut bar;
        ui.spacing_mut().item_spacing.x = 8.0;
        // 左边这一组的底板：先量出它占多宽，再在它下面垫一块。
        // 用 `scope` 包住是为了拿到它的矩形 —— 宽度由内容决定（「第 1–20 条」
        // 会随着条数变长），写死宽度迟早对不上。
        //
        // 底必须画在**内容之下**，但矩形要等内容画完才知道。所以先在图形序列里
        // 占一个空位（`Shape::Noop`），等 scope 出来量到矩形再回填 —— 位置还在
        // 内容之前，自然就压在下面。直接 `add` 一块矩形的话它会盖在字上面。
        let bg_slot = ui.painter().add(egui::Shape::Noop);
        let group = ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let from = state.offset + 1;
        let to = (state.offset + state.hits.len()).min(state.total as usize);
        ui.label(
            RichText::new(if state.hits.is_empty() {
                String::new()
            } else {
                format!("第 {}–{} 条", from, to)
            })
            .size(11.0)
            .color(theme::TEXT_WEAK),
        );
        ui.add_space(10.0);
        ui.label(RichText::new("每页").size(11.0).color(theme::TEXT_WEAK));
        let combo = theme::combo_centered(
            ui,
            "res-page-size",
            RichText::new(state.page_size.to_string()).size(11.5),
            // 64 而不是 52：要放下「100」三个数字 + 文字与箭头之间那道缝。
            // 52 的时候箭头紧贴着数字，看着像压在一起。
            64.0,
            |ui| {
                for size in PAGE_CHOICES {
                    if theme::combo_value(ui, &mut state.page_size, size, &size.to_string())
                        .changed()
                    {
                        // 换了每页条数就回第一页：停在 offset=200 的空白页上
                        // 会让人以为「没结果」，其实是每页变少了。
                        state.offset = 0;
                        action = Some(Action::Search(state.kind));
                    }
                }
            },
        );
        theme::hand(combo);
        });
        let bg = group.response.rect.expand2(egui::vec2(10.0, 0.0));
        ui.painter().set(
            bg_slot,
            egui::Shape::rect_filled(bg, egui::CornerRadius::same(theme::RADIUS_CARD), theme::card_fill()),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let page = state.page_limit();
            let next_ok = state.offset + page < state.total as usize && !state.loading;
            if ui
                .add_enabled(
                    next_ok,
                    egui::Button::new(RichText::new("下一页").size(12.0)),
                )
                .clicked()
            {
                state.offset += page;
                action = Some(Action::Search(state.kind));
            }
            let prev_ok = state.offset > 0 && !state.loading;
            if ui
                .add_enabled(
                    prev_ok,
                    egui::Button::new(RichText::new("上一页").size(12.0)),
                )
                .clicked()
            {
                state.offset = state.offset.saturating_sub(page);
                action = Some(Action::Search(state.kind));
            }
            // 「返回顶部」摆在「上一页」的左边：right_to_left 里后加的排在更左，
            // 所以放在「上一页」之后。已在顶端或没有可滚内容时置灰。
            if ui
                .add_enabled(
                    top_ready,
                    egui::Button::new(RichText::new("返回顶部").size(12.0)),
                )
                .clicked()
            {
                let from = list_out.state.clamped_offset().y;
                state.scroll_top = Some(ScrollTopAnim::start(from, now, animate));
                ui.ctx().request_repaint();
            }
        });
    }

    action
}

/// 「返回顶部」此刻能不能点：滚动区已经离开顶端才算数。
///
/// 判据是 `ScrollArea` 这一帧回报的实际偏移：滚轮、拖动、惯性滚动都归它管，
/// 比在 `State` 里另记一份进度可靠。半像素以内当作还在顶端——像素取整会留
/// 零点几的尾巴，不该让按钮为它亮起来。
fn back_to_top_ready(offset_y: f32) -> bool {
    offset_y > 0.5
}

/// 「返回顶部」最长走多久（秒）。
const SCROLL_TOP_MAX_SECS: f32 = 0.38;
/// 刚离开顶端时走多久（秒）：短距离不拖满整段。
const SCROLL_TOP_MIN_SECS: f32 = 0.22;
/// 超过这个距离就按最长时长走（像素）。
const SCROLL_TOP_FULL_DISTANCE: f32 = 720.0;

/// 一段回顶滚动该走多久：距离越远越长，夹在 0.22–0.38 秒之间。
fn scroll_top_duration(distance: f32) -> f32 {
    let t = (distance.max(0.0) / SCROLL_TOP_FULL_DISTANCE).clamp(0.0, 1.0);
    SCROLL_TOP_MIN_SECS + (SCROLL_TOP_MAX_SECS - SCROLL_TOP_MIN_SECS) * t
}

/// 三次缓出：开头快、结尾缓，不弹跳。
fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// 回顶动画在 `elapsed` 秒时的纵向偏移：从 `from` 单调降到 0。
///
/// `elapsed == 0` 时仍是起点，走满 `duration` 后精确落在 0；时长非正或
/// 起点已在顶端（≤0）时直接给 0，不做无意义的动画。
fn scroll_top_offset(from: f32, duration: f32, elapsed: f32) -> f32 {
    if from <= 0.0 || duration <= 0.0 {
        return 0.0;
    }
    let t = (elapsed / duration).clamp(0.0, 1.0);
    from * (1.0 - ease_out_cubic(t))
}

/// 把 markdown 粗粗压成能看的纯文本。
///
/// 只做几件最影响观感的事：去掉图片、把 `[字](链接)` 留成 `字`、
/// 去掉 `**` `#` 这类标记、砍掉空行。模组简介里常塞一堆徽章图片，
/// 原样显示就是一屏 `[[![Buy me a coffee](https://...)](https://...)]`。
fn plain_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(idx) = rest.find(['[', '!', '*', '`', '#', '<']) {
        out.push_str(&rest[..idx]);
        let tail = &rest[idx..];
        if tail.starts_with('<') {
            // 简介里还混着裸 HTML（`<center>`、`<img src=...>`）。
            // 标签连同它里面的内容一起丢掉，否则会露出半截源码。
            match tail.find('>') {
                Some(end) => rest = &tail[end + 1..],
                None => rest = tail.strip_prefix('<').unwrap_or(tail),
            }
        } else if tail.starts_with('!') && tail[1..].starts_with('[') {
            // 图片：整段直接丢
            if let Some(end) = skip_link(&tail[1..]) {
                rest = &tail[1 + end..];
            } else {
                rest = tail.strip_prefix('!').unwrap_or(tail);
            }
        } else if tail.starts_with('[') {
            // 链接：留文字，丢地址
            match link_parts(tail) {
                Some((label, used)) => {
                    // 标签里还可能套一层图片（徽章就是 `[![图](a)](b)`）
                    out.push_str(&plain_markdown(label));
                    rest = &tail[used..];
                }
                None => {
                    rest = tail.strip_prefix('[').unwrap_or(tail);
                    out.push('[');
                }
            }
        } else if let Some(rest_after) = tail.strip_prefix("**").or_else(|| tail.strip_prefix("__"))
        {
            rest = rest_after;
        } else if tail.starts_with('#') {
            // 标题符号连它后面的那个空格一起吃掉，免得行首留下突兀的空白
            rest = tail
                .strip_prefix("# ")
                .or_else(|| tail.strip_prefix('#'))
                .unwrap_or(tail);
        } else if tail.starts_with('`') {
            rest = tail.strip_prefix('`').unwrap_or(tail);
        } else {
            out.push_str(&tail[..1]);
            rest = &tail[1..];
        }
    }
    out.push_str(rest);

    // 连续空行压成一个，行尾空格去掉
    let mut lines: Vec<&str> = Vec::new();
    for line in out.lines() {
        let line = line.trim_end();
        if line.is_empty() && lines.last().is_some_and(|l: &&str| l.is_empty()) {
            continue;
        }
        lines.push(line);
    }
    lines.join("\n").trim().to_string()
}

/// `[...](...)` 从 `text` 的 `[` 起有多长，`None` 表示没有闭括号。
fn skip_link(text: &str) -> Option<usize> {
    link_parts(text).map(|(_, used)| used)
}

/// 拆 `[标签](地址)`，返回 `(标签, 整段长度)`。
///
/// 括号要按层数配对：徽章的写法是 `[![图](地址)](链接)`，内层图片的
/// `]` 先出现，照着第一个 `]` 切会把整段切成两半、留下半截 `](链接)`。
fn link_parts(text: &str) -> Option<(&str, usize)> {
    if !text.starts_with('[') {
        return None;
    }
    let mut depth = 0usize;
    let mut close = None;
    for (i, c) in text.char_indices() {
        match c {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let close = close?;
    let after = &text[close + 1..];
    if !after.starts_with('(') {
        return None;
    }
    let mut depth = 0usize;
    let mut end = None;
    for (i, c) in after.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    end = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let end = end?;
    Some((&text[1..close], close + 1 + end + 1))
}

/// 详情页：抬头 + 简介 + 所有版本。
///
/// 数据是 `main.rs` 取回来塞进 `state.detail` 的，这里只负责画；
/// 还没到的那部分显示「正在加载」，不会挡住先到的那一半。
fn detail_page(
    ui: &mut egui::Ui,
    state: &mut State,
    instances: &[String],
    worlds: &[String],
    releases: &[crate::versions::Entry],
    // 下载键不再看全局 busy：队列收下就完事，这一页不需要它了。
    _busy: Option<&str>,
    animate: bool,
) -> Option<Action> {
    let target = state.target.clone();
    let world = state.world.clone();
    let mut picked_file: Option<ModFile> = None;
    let mut open_url: Option<String> = None;
    let mut action = None;
    // 抬头这张卡片从「点进详情」那一刻开始往下落。
    //
    // 详情是子页：换页时重置的是 `main.rs` 上那份 `head_drop_at`，点进某个
    // 模组并不会动它，所以这里另记一份，否则抬头在打开的那一帧就已经在位子上。
    let head = theme::head_elapsed(&mut state.detail_head_at, animate, ui.ctx());
    let icons = &mut state.icons;
    let kind = state.kind;
    let view = state.detail.as_mut()?;
    // 下完之后盘上那个 jar 叫什么：认得出中文名就加个前缀，认不出就原样。
    // 只有模组走这条路 —— 数据包和整合包各有各的落点与命名。
    let chinese_file = if kind == aicraft_core::modrinth::ProjectKind::Mod {
        view.detail
            .as_ref()
            .and_then(|d| aicraft_core::modzh::file_label(&d.slug))
    } else {
        None
    };

    // 抬头也收进一张卡片：返回键和标题是这一页的开头，底下才是正文。
    // 卡片自带 16px 内边距，标题于是和下面正文的左边对得上。
    theme::card_drop(ui, theme::drop_progress(head), |ui| {
        // ---- 抬头：返回 + 标题 ----
        ui.horizontal(|ui| {
            // 顺着「需要前置」点进来时，退回原来那个模组而不是一路退回搜索结果：
            // 玩家多半还想回去接着下刚才那一个。
            let back = match &view.from {
                Some((project, title)) => Action::BackDetail(project.clone(), title.clone()),
                None => Action::CloseDetail,
            };
            if theme::dialog_button(ui, "← 返回", true, 74.0).clicked() {
                action = Some(back);
            }
            ui.add_space(8.0);
            // 抬头也跟着正文走：百科给了中文名就用中文名，
            // 否则返回上一页时标题会从「机械动力」跳回「Create」。
            let chinese = view
                .detail
                .as_ref()
                .and_then(|d| aicraft_core::modzh::chinese_name(&d.slug));
            let title = chinese
                .map(|zh| zh.to_string())
                .or_else(|| view.detail.as_ref().map(|d| d.title.clone()))
                .unwrap_or_else(|| view.title.clone());
            ui.label(RichText::new(title).size(17.0).strong());
            if view.detail.is_none() && view.error.is_none() {
                ui.add_space(6.0);
                ui.spinner();
            }
        });
    });
    ui.add_space(10.0);

    // 详情页上也会冒出需要玩家看见的一句提示：比如点「下载」时这份文件已经在本轮的
    // 模组下载任务里排队、或任务窗口正被检查更新 / 更新下载占着。列表页的提示挂在页头，
    // 详情页是整页替换，不在这儿补一行的话玩家点了下载会以为按钮没反应。
    if let Some((text, ok)) = &state.notice {
        ui.label(RichText::new(text).size(11.5).color(if *ok {
            theme::accent_strong()
        } else {
            theme::DANGER
        }));
        ui.add_space(6.0);
    }

    if let Some(error) = &view.error {
        theme::card().show(ui, |ui| {
            ui.label(RichText::new(error).size(12.0).color(theme::DANGER));
        });
    }

    let list_height = (ui.available_height() - 20.0).max(160.0);
    egui::ScrollArea::vertical()
        .id_salt("res-detail")
        .auto_shrink([false, false])
        .max_height(list_height)
        .show(ui, |ui| {
            // 只设上限不够：卡片是按内容撑开的，内容窄的时候它照样
            // 缩回去。把下限一起定死，正文长不长都一样宽。
            ui.set_width(ui.available_width());
            if let Some(detail) = &view.detail {
                let head = detail_head(ui, detail, icons, kind, view.body_open, animate);
                if head.toggle_body {
                    view.body_open = !view.body_open;
                }
                if let Some(url) = head.url {
                    open_url = Some(url);
                }
                ui.add_space(10.0);
            }

            // ---- 需要前置 ----
            //
            // 摆在版本列表上面：前置没装，下面那几十个版本点哪个都白搭。
            if let Some(picked) = required_card(ui, view, icons) {
                action = Some(picked);
            }

            // ---- 版本列表 ----
            //
            // 先画筛选（它要可变借用 `view`），再取过滤后的列表：
            // 反过来的话 `versions` 会一直借着 `view` 不放。
            let (picked_world, picked_target) =
                detail_filters(ui, view, instances, &target, &world, worlds, kind, releases);
            if let Some(picked) = picked_world {
                state.world = Some(picked);
            }
            // 换了安装目标：只把选择往上抛，`state.target` 由 `main.rs` 收到
            // 动作之后才改（这一帧剩下的行仍按旧目标画，下一帧整体换过去）。
            if let Some(name) = picked_target {
                action = Some(Action::PickTarget(name));
            }
            ui.add_space(6.0);

            let shown = view.visible_versions().len();
            let (pinned, groups) = view.grouped_versions();
            let total_versions = view.versions.as_ref().map(Vec::len).unwrap_or(0);
            ui.horizontal(|ui| {
                let head = if view.versions.is_some() {
                    format!("所有版本（{} / {}）", shown, total_versions)
                } else {
                    "所有版本".to_string()
                };
                ui.label(RichText::new(head).size(13.0).strong());
                if view.versions.is_none() && view.error.is_none() {
                    ui.spinner();
                }
            });
            ui.add_space(4.0);

            if view.versions.is_some() && shown == 0 {
                ui.add_space(16.0);
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new("当前筛选条件下没有版本")
                            .size(12.0)
                            .color(theme::TEXT_WEAK),
                    );
                    ui.add_space(3.0);
                    ui.label(
                        RichText::new("请放宽加载器或游戏版本筛选")
                            .size(11.0)
                            .color(theme::TEXT_FAINT),
                    );
                });
            }

            ui.spacing_mut().item_spacing.y = 6.0;
            // 整合包不需要「装进哪个实例」这个前提：它自己长成一个新实例。
            // 下载键不再看全局 `busy`：资源下载走的是队列，点下去只是排进来，
            // 前面还有几份在下也不耽误继续排。真正会挡住的是「正在装游戏」
            // 那种整机任务 —— 那时候磁盘和网络都在别处，排进来也只会干等。
            let can_install = (target.is_some() || !kind.installs_into_instance())
                && (world.is_some() || !kind.installs_into_world());

            // ---- 置顶的那一个 ----
            //
            // 整页只有这一个「最新版」，其余全按游戏版本收进分组。
            if let Some(version) = pinned {
                let marks = Marks {
                    matched_game: view
                        .matches_game(version)
                        .then(|| view.preferred_game().cloned())
                        .flatten(),
                    pinned: true,
                };
                if version_row(ui, version, can_install, &marks)
                    && let Some(file) = &version.file {
                    picked_file = Some(file.clone());
                }
                if !groups.is_empty() {
                    ui.add_space(4.0);
                }
            }

            // ---- 按游戏版本分组 ----
            //
            // 一个分组的表头与它下面那些行共用一张卡片：同一游戏版本的三种
            // 加载器本来就该读成「一组」，各自一张卡片反而像三件不相干的东西。
            let mut toggle: Option<(String, bool)> = None;
            // 先把组名抄出来：`groups` 借着 `view` 的版本列表不放，
            // 下面改 `toggled` 时需要可变借用。
            let group_names: Vec<String> = groups.iter().map(|g| g.game.clone()).collect();
            for group in &groups {
                let open = view.group_open(&group.game);
                let (clicked, picked) = group_card(
                    ui,
                    &group.game,
                    &group.versions,
                    open,
                    can_install,
                    animate,
                );
                if clicked {
                    toggle = Some((group.game.clone(), !open));
                }
                if let Some(index) = picked
                    && let Some(file) = &group.versions[index].file {
                    picked_file = Some(file.clone());
                }
                ui.add_space(2.0);
            }
            if let Some((game, open)) = toggle {
                view.set_group_open(&game, open, &group_names);
            }

            // ---- 断了就重来 ----
            //
            // 出错时下面整片是空的，玩家能点的只有「← 返回」，退出去再进来
            // 还得重新找一遍这个模组。在这儿摆一颗刷新图标，点一下原样重取。
            //
            // 34 比标题行那颗 20 大一截：周围没有字衬着，20 会小得像句点。
            if view.error.is_some() {
                ui.add_space(28.0);
                ui.vertical_centered(|ui| {
                    if theme::refresh_button_sized(ui, true, 34.0)
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        action = Some(Action::RetryDetail(
                            view.project.clone(),
                            view.title.clone(),
                            view.from.clone(),
                        ));
                    }
                });
            }
        });

    if let Some(url) = open_url {
        action = Some(Action::OpenUrl(url));
    }
    if let Some(file) = picked_file {
        if kind.installs_into_instance() && target.is_none() {
            state.notice = Some(("暂无可用实例，请先安装游戏版本".to_string(), false));
        } else if kind.installs_into_world() && world.is_none() {
            state.notice = Some(("暂无存档，请先启动一次游戏以生成存档".to_string(), false));
        } else {
            // 标题行不再重复一句「正在下载」：底下那条进度卡片说得更全，
            // 两处一起报只会让页头一直在跳。
            state.notice = None;
            action = Some(if kind.installs_into_world() {
                Action::InstallDatapack(file)
            } else if kind.installs_into_instance() {
                Action::InstallFile(file, chinese_file.clone())
            } else {
                Action::DownloadPack(file)
            });
        }
    }
    action
}

/// 详情页里那排外链按钮。
///
/// 宽度按文字量出来再留一点余量 —— `dialog_button` 的 `min_width` 是下限
/// 不是自适应，给死值反而会把长标签截掉。
fn link_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let width = ui
        .painter()
        .layout_no_wrap(
            label.to_owned(),
            FontId::new(13.5, egui::FontFamily::Proportional),
            theme::TEXT,
        )
        .size()
        .x
        + 26.0;
    theme::dialog_button(ui, label, true, width)
}

/// 只留下「真能交给系统去打开」的链接。
///
/// 这些地址有一段来自别人填的字段（模组作者写的源码、问题反馈、项目 slug），
/// 中间没有任何一环替我们验证过协议。`explorer.exe` 拿到的却是一整串
/// 「你想打开什么」，`file:///…exe` 会被当成「运行它」。所以画按钮之前先过
/// 一遍 [`aicraft_core::transport::is_openable_url`]，不是网页的那几条直接丢掉。
fn openable_links(links: Vec<(&str, String)>) -> Vec<(&str, String)> {
    links
        .into_iter()
        // 换成规整过的那个串：检查的和后来点开用的要是同一份。
        .filter_map(|(label, url)| {
            aicraft_core::transport::openable_url(&url).map(|url| (label, url))
        })
        .collect()
}

/// 这个项目在 Modrinth 上的主页地址。
///
/// 三类东西在站点上分属不同目录，slug 之前那一段就是 `ProjectKind::id()`。
fn project_page_url(kind: ProjectKind, slug: &str) -> String {
    format!("https://modrinth.com/{}/{}", kind.id(), slug)
}

/// MC 模组百科的条目地址。
fn mcmod_page_url(class_id: &str) -> String {
    format!("https://www.mcmod.cn/class/{}.html", class_id)
}

/// 详情页顶部的简介卡片。点了外链就把地址传出去。
/// 详情抬头那一张卡片里，玩家这一帧干了什么。
///
/// 原来只返回一个「要打开的网址」，加上可折叠的正文之后就有两件事了；
/// 再多攒几件就该换成 `enum` 了，现在两件，用结构体最省事。
#[derive(Default)]
struct HeadAction {
    /// 点了某颗外链按钮。
    url: Option<String>,
    /// 点了正文右边那颗箭头，要把介绍摊开 / 收起。
    toggle_body: bool,
}

fn detail_head(
    ui: &mut egui::Ui,
    detail: &ModDetail,
    icons: &mut icons::Cache,
    kind: ProjectKind,
    body_open: bool,
    animate: bool,
) -> HeadAction {
    let mut out = HeadAction::default();
    theme::card().show(ui, |ui| {
        // 这张卡片里全是短行（标题 / 数据 / 标签 / 一行简介 / 链接），全局那
        // 9 像素的行距叠在 16 的内边距里显得空，几行下来就是一大片留白。
        // 卡片内部自己紧一档 —— 只改这一张，别去动全局。
        ui.spacing_mut().item_spacing.y = 4.0;
        // 卡片按内容撑宽：收起时最宽的是那排外链按钮，展开时正文按整行量宽。
        // 只给下限不够 —— 正文那块是按整行量宽再占位的，会把卡片顶宽一点点，
        // 两态就差了这么一截。上下限一起钉死，摊不摊开都一个宽。
        ui.set_width(ui.available_width());
        let (slot, _) = ui.allocate_exact_size(
            Vec2::new(ui.available_width(), DETAIL_ICON + 6.0),
            Sense::hover(),
        );
        let icon_rect = egui::Rect::from_min_size(slot.min, Vec2::splat(DETAIL_ICON));
        icons.want(&detail.id, detail.icon_url.as_deref());
        match icons.texture(&detail.id) {
            Some(texture) => {
                egui::Image::from_texture(texture)
                    .corner_radius(ICON_ROUNDING)
                    .paint_at(ui, icon_rect);
            }
            None => {
                ui.painter().rect_filled(
                    icon_rect,
                    CornerRadius::same(ICON_ROUNDING),
                    theme::BG_BOTTOM,
                );
            }
        }
        let text_left = icon_rect.right() + 12.0;
        let room = (slot.right() - text_left).max(60.0);
        // 和列表里一样：百科给了中文名就用中文名当主标题，英文名缩在后面。
        let chinese = aicraft_core::modzh::chinese_name(&detail.slug);
        let title = elide(
            ui,
            chinese.unwrap_or(detail.title.as_str()),
            FontId::new(16.0, egui::FontFamily::Proportional),
            theme::TEXT,
            room,
        );
        let title_width = title.size().x;
        ui.painter()
            .galley(egui::pos2(text_left, slot.top() + 6.0), title, theme::TEXT);
        if chinese.is_some() {
            let left = text_left + title_width + 8.0;
            let rest = (slot.right() - left).max(0.0);
            if rest > 30.0 {
                let en = elide(
                    ui,
                    &detail.title,
                    FontId::proportional(11.5),
                    theme::TEXT_FAINT,
                    rest,
                );
                ui.painter()
                    .galley(egui::pos2(left, slot.top() + 10.0), en, theme::TEXT_FAINT);
            }
        }
        let sub = if detail.author.is_empty() {
            detail.description.clone()
        } else {
            format!("by {}　·　{}", detail.author, detail.description)
        };
        let sub = elide(ui, &sub, FontId::proportional(11.0), theme::TEXT_WEAK, room);
        ui.painter().galley(
            egui::pos2(text_left, slot.top() + 32.0),
            sub,
            theme::TEXT_WEAK,
        );

        ui.add_space(2.0);
        // 不用 ♡ 这类符号：默认字体里没有，会显示成方块
        let mut stats = vec![
            format!("↓ {} 下载", detail.downloads_text()),
            format!("{} 人收藏", detail.follows_text()),
        ];
        if !detail.license.is_empty() {
            stats.push(format!("许可 {}", detail.license));
        }
        if !detail.updated.is_empty() {
            stats.push(format!("更新于 {}", detail.updated));
        }
        ui.label(
            RichText::new(stats.join("　·　"))
                .size(11.0)
                .color(theme::TEXT_FAINT),
        );

        ui.add_space(1.0);
        // ---- 正文：默认收起，标签行右端一颗箭头拉开 ----
        //
        // 收起时只留第一行（用 `elide` 收尾），让玩家知道这段介绍大概在说什么，
        // 又不至于把下面的版本列表顶出屏幕。箭头跟分组表头那颗是同一颗三角，
        // 收起朝右、展开朝下，两头是同一个形状转过 90°。
        //
        // 它原先自己占一行（左边那行预览、右边箭头），和标签行之间还夹着一段
        // 空隙。玩家说「可以把展开箭头和标签平齐」，那就并到标签行右端：标签在
        // 这头、箭头在那头，中间的空当本身就是留白，不用再单独占一行。
        let body = plain_markdown(detail.body.trim());
        let has_arrow = body_needs_arrow(&body);
        // 展开进度：0 收起、1 摊开，中间走一段动画。
        //
        // 关掉界面动画时直接给两头，不去问动画管理器 —— 问了的话第一帧
        // 还会停在上次停的地方，关掉动画反而要等它走完。
        // id 里带上项目 id：换一个模组就是一段新动画，不会从上一次的
        // 半开状态接着走。
        let open_t = if !has_arrow {
            0.0
        } else if animate {
            ui.ctx().animate_bool_with_time_and_easing(
                ui.make_persistent_id(("res-body-open", detail.id.as_str())),
                body_open,
                BODY_ANIM_SECS,
                egui::emath::easing::cubic_out,
            )
        } else if body_open {
            1.0
        } else {
            0.0
        };
        let mut toggle_body = false;
        ui.horizontal_wrapped(|ui| {
            for loader in &detail.loaders {
                if let Some(kind) = LoaderKind::from_id(loader) {
                    theme::chip_loader_plain(ui, Some(kind), kind.label());
                }
            }
            for cat in &detail.categories {
                if LoaderKind::from_id(cat).is_some() {
                    continue;
                }
                let label = aicraft_core::modrinth::category_label(cat)
                    .map(str::to_string)
                    .unwrap_or_else(|| cat.clone());
                theme::chip(ui, &label);
            }
            if has_arrow {
                // 靠右放：这一行剩下的宽度全给它，箭头就落在右端，纵向跟标签
                // 居中对齐。标签多到换行时它跟着最后一行走，不会独自留在上面。
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    // 箭头本身也要能点，所以给它一块 18×18 的实心区域。
                    let (hit, response) =
                        ui.allocate_exact_size(Vec2::splat(18.0), Sense::click());
                    // 箭头跟着进度转，不在两态之间硬切 —— 硬切的话动画走到一半会跳一下。
                    if response.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    let color = theme::hover_fill(
                        theme::TEXT_WEAK,
                        theme::TEXT,
                        theme::hover_t(ui.ctx(), response.id.with("hover"), response.hovered()),
                    );
                    ui.painter().add(egui::Shape::convex_polygon(
                        group_tri_points(hit.center(), open_t),
                        color,
                        Stroke::NONE,
                    ));
                    toggle_body = response.clicked();
                });
            }
        });
        if toggle_body {
            out.toggle_body = true;
        }

        if has_arrow {
            // 简介只用**一份**排版：按整行宽度排好的全文，从槽顶开始画。
            // 收起/展开/收起过程中都画在同一个位置、同一个字宽，只改裁剪框的
            // 高度 —— 露出的行数变多/变少，文字本身一像素都不动。
            //
            // 以前这里画两份：预览首行淡出 + 正文从 preview_h 处往上顶。
            // 总高度虽连续（#140），但正文第一行每帧都在往上挪、还和淡出的预览
            // 首行叠在一起，玩家看到的就是「简介还是会动」。
            let room = ui.available_width();
            let body_galley = ui.painter().layout(
                body.clone(),
                FontId::proportional(11.5),
                theme::TEXT_WEAK,
                room,
            );
            // 收起态只露第一行：高度取第一行的底边（含字体上下留白），
            // 和旧预览的 elide 单行等高，卡片收起时的高度不变。
            let first_line_h = body_galley
                .rows
                .first()
                .map_or(body_galley.size().y, |row| row.max_y().max(0.0));
            // 完全展开后仍然限高：有的项目把整个更新日志都塞在正文里。
            let full_h = body_galley.size().y.min(BODY_MAX_H);
            let visible_h = intro_visible_height(open_t, first_line_h, full_h);
            let (slot, _) = ui.allocate_exact_size(Vec2::new(room, visible_h), Sense::hover());
            if visible_h > 0.0 {
                let slot_rect =
                    egui::Rect::from_min_size(slot.min, Vec2::new(room, visible_h));
                let clip = ui.clip_rect().intersect(slot_rect);
                // 只有完全展开、且目标就是展开时，内部滚动才交还给玩家。
                // 过渡途中（以及收起态）把内部偏移钉在 0、关掉滚轮/拖动：
                // ① 文字起点始终是槽顶；② 收起第一帧就把上次滚到的位置归零，
                // 再展开一定从第一行开始；③ 收起预览不截走外层页面的滚轮。
                let fully_open = body_open && open_t >= 1.0;
                // 子区域按**全文**高度开，只让裁剪框停在当前可见高度上；
                // 直接按 `visible_h` 开会让正文以为自己只能露这么多、在里面滚。
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(egui::Rect::from_min_size(
                            slot.min,
                            Vec2::new(room, body_galley.size().y),
                        ))
                        .layout(egui::Layout::top_down(egui::Align::Min)),
                );
                child.set_clip_rect(clip);
                // 裁剪框收在正文右沿，外展的条子会被裁光；这里保持内展。
                child.spacing_mut().scroll.bar_outer_margin = 0.0;
                let mut area = egui::ScrollArea::vertical()
                    .id_salt("res-detail-body")
                    .max_height(visible_h)
                    // 默认最小 64 会把收起态/过渡初段的滚动区撑到 64 高，
                    // 比槽高出一截；这里让它严格等于当前可见高度。
                    .min_scrolled_height(0.0)
                    .auto_shrink([false, true]);
                if !fully_open {
                    area = area
                        .scroll_bar_visibility(
                            egui::scroll_area::ScrollBarVisibility::AlwaysHidden,
                        )
                        .scroll_source(egui::scroll_area::ScrollSource::NONE)
                        .vertical_scroll_offset(0.0);
                }
                let _area_output = area.show(&mut child, |ui| {
                    let (rect, _) =
                        ui.allocate_exact_size(body_galley.size(), Sense::hover());
                    ui.painter()
                        .galley(rect.min, body_galley.clone(), theme::TEXT_WEAK);
                });
                // 测试钩子：简介内部滚动区的真实 id（它嵌在卡片与子 Ui 里，
                // 顶层 `ui.make_persistent_id` 猜不到）；正式构建不包含。
                #[cfg(test)]
                ui.ctx().data_mut(|d| {
                    d.insert_temp(
                        egui::Id::NULL.with(("res-detail-body-id", detail.id.as_str())),
                        _area_output.id,
                    );
                });
            }
        } else if !body.trim().is_empty() {
            // 一行就说得完：收起来就是全文，箭头点下去什么都不会变，
            // 干脆不画，直接当正文显示。
            ui.add_space(4.0);
            ui.label(RichText::new(body).size(11.5).color(theme::TEXT_WEAK));
        }

        // 项目主页和百科页永远排在最前：想看清楚这是个什么东西，
        // 这两个页面比卡片里这几行字有用得多。
        // 老接口偶尔不给 slug，那就退回用项目 id：Modrinth 的地址两样都认。
        let handle = if detail.slug.is_empty() {
            detail.id.as_str()
        } else {
            detail.slug.as_str()
        };
        let mut links: Vec<(&str, String)> = vec![
            ("Modrinth 页面", project_page_url(kind, handle)),
        ];
        if kind == ProjectKind::Mod
            && let Some(id) = aicraft_core::modnames::mcmod_id(&detail.slug) {
            links.push(("MC 模组百科", mcmod_page_url(id)));
        }
        for (label, url) in [
            ("源码", detail.source_url.clone()),
            ("问题反馈", detail.issues_url.clone()),
        ] {
            if let Some(url) = url {
                links.push((label, url));
            }
        }
        // 源码与问题反馈是模组作者在 Modrinth 项目页上自己填的，拼出来的
        // Modrinth 地址里也带着作者定的 slug。这些字符串最后要交给
        // `explorer.exe`，所以统一过一遍协议白名单：不是网页的那几条干脆
        // 不画，免得玩家点了一颗没反应的按钮。
        let links = openable_links(links);
        if !links.is_empty() {
            ui.add_space(2.0);
            // 按钮宽度跟着字走：这几个标签长短差得多，一律 84 会把
            // 「MC 模组百科」挤成省略号。窄窗口里让它们自己换行。
            ui.horizontal_wrapped(|ui| {
                for (label, url) in links {
                    if link_button(ui, label).clicked() {
                        out.url = Some(url);
                    }
                }
            });
        }
    });
    out
}

/// 详情页的版本筛选。两张表都在本地列表里找，不重新请求。
///
/// 版本下拉里先列**官方全部正式版**，再接上「这个模组自己提到过的、官方
/// 清单里没有的」那些版本号（快照、整合包私版）：前者让玩家能把还没装的
/// 版本也筛出来，后者保证这个模组真正支持的那几个怪版本号也点得到。
///
/// 返回玩家在这一排里改出来的 `(存档名, 安装目标)`：存档只有数据包会改，
/// 安装目标只有 `installs_into_instance()` 的类别才有下拉。两者都只把
/// 「玩家选了什么」交上去，不改 `state`。
// 这一排控件要同时读控件、状态、两份清单与实例名单，摊开比临时收进一个结构体清楚。
#[allow(clippy::too_many_arguments)]
fn detail_filters(
    ui: &mut egui::Ui,
    view: &mut DetailView,
    instances: &[String],
    target: &Option<String>,
    world: &Option<String>,
    worlds: &[String],
    kind: ProjectKind,
    releases: &[crate::versions::Entry],
) -> (Option<String>, Option<String>) {
    let mut picked_world: Option<String> = None;
    let mut picked_target: Option<String> = None;
    let mut all_loaders: Vec<LoaderKind> = Vec::new();
    let mut all_versions: Vec<String> = Vec::new();
    if let Some(all) = &view.versions {
        for v in all {
            for l in &v.loaders {
                if let Some(kind) = LoaderKind::from_id(l)
                    && !all_loaders.contains(&kind) {
                    all_loaders.push(kind);
                }
            }
            for gv in &v.game_versions {
                if !all_versions.contains(gv) {
                    all_versions.push(gv.clone());
                }
            }
        }
    }
    // 官方正式版先铺满，再补上这个模组提到过、官方清单里没有的那些。
    // 补的时候保持它自己的顺序：那些多半是快照或私版，按版本号排没意义。
    let official = official_versions(releases, &[]);
    let mut choices: Vec<String> = official;
    for version in all_versions {
        if !choices.contains(&version) {
            choices.push(version);
        }
    }
    let all_versions = choices;

    ui.horizontal(|ui| {
        // 资源包和光影包的版本列表里不会有加载器，摆一个永远筛空的
        // 下拉框只会让人以为「这模组坏了」。
        if kind.has_loader() {
            let loader_label = view
                .loader
                .map(|l| l.label().to_string())
                .unwrap_or_else(|| "全部加载器".to_string());
            let combo = theme::combo_centered(
                ui,
                "res-detail-loader",
                RichText::new(loader_label).size(12.0),
                112.0,
                |ui| {
                    theme::combo_value(ui, &mut view.loader, None, "全部加载器");
                    for kind in &all_loaders {
                        theme::combo_value(ui, &mut view.loader, Some(*kind), kind.label());
                    }
                },
            );
            theme::hand(combo);
        }

        let version_label = view
            .game_version
            .clone()
            .unwrap_or_else(|| "全部版本".to_string());
        let combo = theme::combo_centered(
            ui,
            "res-detail-version",
            RichText::new(version_label).size(12.0),
            112.0,
            |ui| {
                theme::combo_value(ui, &mut view.game_version, None, "全部版本");
                for gv in &all_versions {
                    theme::combo_value(ui, &mut view.game_version, Some(gv.clone()), gv);
                }
            },
        );
        theme::hand(combo);

        // 数据包要挑存档，这里也放一个：进详情页之后发现挑错了，
        // 不必退回列表页再改一次。
        if kind.installs_into_world() {
            let current = world
                .clone()
                .unwrap_or_else(|| "（暂无存档）".to_string());
            let enabled = !worlds.is_empty();
            let mut choice = world.clone();
            ui.add_enabled_ui(enabled, |ui| {
                let combo = theme::combo_centered(
                    ui,
                    "res-detail-world",
                    RichText::new(current).size(12.0),
                    150.0,
                    |ui| {
                        for name in worlds {
                            theme::combo_value(ui, &mut choice, Some(name.clone()), name);
                        }
                    },
                );
                theme::hand(combo);
            });
            if choice != *world {
                picked_world = choice;
            }
        }

        // 装到哪一份实例：和左边两颗筛选胶囊同款，点开列全部已安装实例。
        // 整合包不会装进任何现有实例，说「装进 X」是在骗人，那一类不摆。
        // 数据包不再把存档名拼进来——右边那颗存档胶囊已经写着了。
        if kind.installs_into_instance() {
            let label = match target.as_deref() {
                Some(t) => format!("安装到 {t}"),
                None => "暂无可用实例".to_string(),
            };
            let width = detail_target_width(ui, &label);
            let enabled = !instances.is_empty();
            let mut choice = target.clone();
            ui.add_enabled_ui(enabled, |ui| {
                let combo = theme::combo_centered(
                    ui,
                    "res-detail-target",
                    RichText::new(&label).size(12.0),
                    width,
                    |ui| {
                        for name in instances {
                            theme::combo_value(ui, &mut choice, Some(name.clone()), name);
                        }
                    },
                );
                theme::hand(combo);
            });
            if choice != *target {
                picked_target = choice;
            }
        }
    });
    (picked_world, picked_target)
}

/// 详情页「安装到」胶囊的宽度：按胶囊上的字量出来，夹在 150–176 之间。
///
/// 字少时比左边两颗筛选胶囊（112 宽）宽一点，容得下「安装到」加一段实例名；
/// 宽度按居中标签的对称余量算（见 `theme::centered_label_width`）：标签居中后
/// 右边不压箭头，中心才和菜单项文字落在同一条竖线上。字再多也只给到 176，
/// 超出部分由 `combo_centered` 自己截断，不把整行挤到换行。
fn detail_target_width(ui: &egui::Ui, label: &str) -> f32 {
    let text_w = ui
        .painter()
        .layout_no_wrap(
            label.to_owned(),
            FontId::proportional(12.0),
            theme::TEXT,
        )
        .size()
        .x;
    theme::centered_label_width(ui, text_w).clamp(150.0, 176.0)
}

/// 分组卡片的表头高度。
const GROUP_HEAD_H: f32 = 34.0;

/// 分组卡片里一行版本的高度。
///
/// 比独立卡片（54）矮两像素：行与行之间靠细线分隔，不再各留一圈边距。
const GROUP_ROW_H: f32 = 52.0;

/// 展开的分组底部留的那点白。
const GROUP_PAD_H: f32 = 4.0;

/// 分组展开 / 收起各用多久（秒）。
///
/// 比换页慢：这里长出来的是一整块版本行，太快会像闪了一下。
const GROUP_ANIM_SECS: f32 = theme::MID_SECS;

/// 分组卡片在展开进度 `t`（0 收起、1 展开）这一刻有多高。
///
/// 卡片是一路「长」出来的，不是画完再淡入：底边往下走，行一行一行从表头后面
/// 露出来 —— 这就是「拉」的手感。所以宽度不用算，高度得按进度给。
fn group_height(t: f32, rows: usize) -> f32 {
    let t = t.clamp(0.0, 1.0);
    GROUP_HEAD_H + (GROUP_ROW_H * rows as f32 + GROUP_PAD_H) * t
}

/// 分组表头那颗三角在展开进度 `t` 这一刻的三个顶点。
///
/// 收起时朝右（`▶`）、展开时朝下（`▼`），两头正好是同一颗三角形转过 90°：
/// 所以这里直接转，不另画一个形状 —— 两态之间硬切的话，动画走到一半会跳一下。
fn group_tri_points(center: egui::Pos2, t: f32) -> Vec<egui::Pos2> {
    let angle = t.clamp(0.0, 1.0) * std::f32::consts::FRAC_PI_2;
    let (sin, cos) = angle.sin_cos();
    [(4.0, 0.0), (-2.5, -4.0), (-2.5, 4.0)]
        .into_iter()
        .map(|(x, y)| egui::pos2(center.x + x * cos - y * sin, center.y + x * sin + y * cos))
        .collect()
}

/// 这一刻分组的展开进度：收起 0、展开 1，中间是动画。
///
/// 关了界面动画就直接给两头，不去问动画管理器 —— 问了的话第一帧还会停在
/// 半路上（管理器只认「上次停在哪儿」），关掉动画反而要等它走完。
fn group_openness(ctx: &egui::Context, id: egui::Id, open: bool, animate: bool) -> f32 {
    if !animate {
        return if open { 1.0 } else { 0.0 };
    }
    ctx.animate_bool_with_time_and_easing(
        id,
        open,
        GROUP_ANIM_SECS,
        egui::emath::easing::cubic_out,
    )
}

/// 表头悬停高亮时四个角的圆角。
///
/// 上沿永远跟着卡片的圆角走（减掉那 1 像素的内缩）。下沿要看展开没展开：
/// **收起时表头自己就是卡片的下边缘**，这时候再给方角，指针一放上去就会从
/// 卡片的两道圆角里探出两个直角 —— 还没点下去就先看见卡片像裂了。
/// 展开时下沿接着版本行，方角是对的（不然中间会凹进去一块）。
fn head_hover_corners(open: bool) -> CornerRadius {
    if open {
        CornerRadius {
            nw: theme::RADIUS_CARD,
            ne: theme::RADIUS_CARD,
            sw: 0,
            se: 0,
        }
    } else {
        CornerRadius::same(theme::RADIUS_CARD)
    }
}

/// 一个游戏版本分组的整张卡片：表头 `▸ 1.21.1　12 个版本` 加（展开时的）若干行。
///
/// `open` 传进来是当前状态，点一下就变成 `!open`；调用方拿返回值去写回
/// `DetailView::toggled`（不能在里面改，那个 `HashMap` 属于 `view`，
/// 而这里正借着它读版本列表）。
///
/// 返回 `(表头被点了吗, 点了下载的是第几行)`。
fn group_card(
    ui: &mut egui::Ui,
    game: &str,
    versions: &[&ModVersion],
    open: bool,
    can_install: bool,
    animate: bool,
) -> (bool, Option<usize>) {
    let width = ui.available_width();
    // 展开进度：收起是 0、展开是 1。卡片高度、行露出来多少、箭头朝哪儿全看它。
    let open_t = group_openness(
        ui.ctx(),
        ui.scope_id().with(("res-group-anim", game)),
        open,
        animate,
    );
    let height = group_height(open_t, versions.len());
    let (slot, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let rect = slot.shrink2(Vec2::new(0.0, 1.0));
    ui.painter()
        .rect_filled(rect, CornerRadius::same(theme::RADIUS_CARD), theme::card_fill());
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(theme::RADIUS_CARD),
        Stroke::new(1.0, theme::BORDER),
        StrokeKind::Inside,
    );

    // ---- 表头：整条都能点，点了收起 / 展开 ----
    let head_rect = egui::Rect::from_min_size(rect.min, Vec2::new(rect.width(), GROUP_HEAD_H));
    let response = ui.interact(
        head_rect,
        ui.scope_id().with(("res-group", game)),
        Sense::click(),
    );
    let head_hot = theme::hover_t(ui.ctx(), response.id.with("hover"), response.hovered());
    if head_hot > 0.0 {
        // 只亮表头那一块：整张卡片跟着高亮会让人分不清点的是表头还是某一行。
        // 圆角跟着「这一帧还看得见身子吗」走，不是跟着 `open`：
        // 收起的路上身子还没缩完，这时圆角已经切回方形，就会又露出两个直角。
        ui.painter().rect_filled(
            head_rect.shrink(1.0),
            head_hover_corners(open_t > 0.0),
            theme::hover_fill(egui::Color32::TRANSPARENT, theme::BG_BOTTOM, head_hot),
        );
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    let inner = head_rect.shrink2(Vec2::new(12.0, 0.0));
    // 三角用画的不塞字符：`▶`/`▸` 在中文字体里有没有全看运气
    let tri = egui::pos2(inner.left() + 4.0, head_rect.center().y);
    let color = theme::TEXT_WEAK;
    ui.painter().add(egui::Shape::convex_polygon(
        group_tri_points(tri, open_t),
        color,
        Stroke::NONE,
    ));

    let text_left = inner.left() + 16.0;
    ui.painter().text(
        egui::pos2(text_left, head_rect.center().y),
        Align2::LEFT_CENTER,
        game,
        FontId::new(12.5, egui::FontFamily::Proportional),
        theme::TEXT,
    );
    let galley = ui.painter().layout_no_wrap(
        game.to_string(),
        FontId::new(12.5, egui::FontFamily::Proportional),
        theme::TEXT,
    );
    ui.painter().text(
        egui::pos2(text_left + galley.size().x + 8.0, head_rect.center().y),
        Align2::LEFT_CENTER,
        format!("{} 个版本", versions.len()),
        FontId::proportional(10.5),
        theme::TEXT_FAINT,
    );

    // ---- 展开的那些行：同一张卡片里，行与行之间只隔一条细线 ----
    //
    // 越过卡片底边的部分要裁掉：还没拉出来的那截藏在表头后面，就该看不见。
    // 裁剪比「画不画」准 —— 一行 52 像素，动画走到一半总是半行，
    // 按行号整行整行地开关会一路一顿一顿地跳。
    let mut picked = None;
    if open_t > 0.0 {
        // 裁剪交给 `clip_rect`：`interact` 会拿它跟自己那块矩形求交，
        // 所以被切掉的那半行连鼠标都摸不到，不会出现「看不见却能点」。
        let clip_before = ui.clip_rect();
        ui.set_clip_rect(clip_before.intersect(rect));
        let line = Stroke::new(1.0, theme::BORDER);
        for (index, version) in versions.iter().enumerate() {
            let top = head_rect.max.y + GROUP_ROW_H * index as f32;
            let row = egui::Rect::from_min_size(
                egui::pos2(rect.left(), top),
                Vec2::new(rect.width(), GROUP_ROW_H),
            );
            // 表头下面那条线由第一条自己的上沿画，免得两处各画一条、叠成两像素
            ui.painter().line_segment(
                [
                    egui::pos2(rect.left() + 12.0, top),
                    egui::pos2(rect.max.x - 12.0, top),
                ],
                line,
            );
            // 分组本身已经说明了游戏版本，行里不再重复打标记
            if draw_version_row(
                ui,
                row.shrink2(Vec2::new(0.0, 1.0)),
                None,
                version,
                can_install,
                &Marks::default(),
            ) {
                picked = Some(index);
            }
        }
        ui.set_clip_rect(clip_before);
    }

    (response.clicked(), picked)
}

/// 一行版本要打的标记。
///
/// `matched_game` 只用来决定卡片描边（能装进当前实例的那几行亮一圈主题色），
/// 不再在标题旁边打「支持 xxx」——置顶那一行和分组标题都已经说清楚了，
/// 同一句话写三遍只是噪音。
#[derive(Default)]
struct Marks {
    matched_game: Option<String>,
    /// 是不是置顶的那一条（标题旁打「适配当前版本」）。
    pinned: bool,
}

/// 置顶那条的标记文案。
const PINNED_LABEL: &str = "适配当前版本";

/// 标记之间、以及标记与版本号之间的间隙。
const BADGE_GAP: f32 = 6.0;

/// 一个标记要多宽（文字宽 + 左右内边距）。
fn badge_width(ui: &egui::Ui, text: &str) -> f32 {
    let galley = ui.painter().layout_no_wrap(
        text.to_string(),
        FontId::proportional(10.0),
        theme::TEXT_WEAK,
    );
    galley.size().x + 14.0
}

/// 在 `x` 处画一个小标记，纵向以 `center_y` 为中线，返回它占的宽度。
///
/// `center_y` 要传**标题那一行的视觉中线**（`inner.top() + 行高 / 2`），
/// 不能拿标题的顶端当基准——那样标记会整体浮在字上面，看着像歪了。
///
/// 右边留的宽度不够时干脆不画：挤到「下载」按钮上比没有更难看。
fn badge(
    ui: &egui::Ui,
    x: f32,
    center_y: f32,
    text: &str,
    fill: Color32,
    color: Color32,
    limit_x: f32,
) -> f32 {
    let width = badge_width(ui, text);
    if x + width > limit_x {
        return 0.0;
    }
    let rect = egui::Rect::from_center_size(
        egui::pos2(x + width / 2.0, center_y),
        Vec2::new(width, 18.0),
    );
    ui.painter().rect_filled(rect, CornerRadius::same(theme::RADIUS_CHIP), fill);
    // 中文字体整体上移了 6%（`install_cjk_font` 的 `y_offset_factor`），
    // 小号字在这个高度上偏得比较明显，这里补回半个像素。
    ui.painter().text(
        rect.center() + Vec2::new(0.0, 0.5),
        Align2::CENTER_CENTER,
        text,
        FontId::proportional(10.0),
        color,
    );
    width
}

/// 版本列表里一个独立的行（置顶那一条）：自己是一张卡片。点「下载」返回 `true`。
fn version_row(ui: &mut egui::Ui, version: &ModVersion, can_install: bool, marks: &Marks) -> bool {
    let (slot, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 54.0), Sense::click());
    let rect = slot.shrink2(Vec2::new(0.0, 1.0));
    draw_version_row(ui, rect, Some(&response), version, can_install, marks)
}

/// 在给定矩形里画一行版本。
///
/// `hover` 传 `Some` 时按「自己占一整张卡片」的画法（悬停换底色、四周描边）；
/// 分组卡片里的行传 `None`：它们共用外层那一张卡片，悬停只让文字那一块亮一下，
/// 描边交给分组去画——每行各描一圈会把一张卡片切成一摞卡片。
fn draw_version_row(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    hover: Option<&egui::Response>,
    version: &ModVersion,
    can_install: bool,
    marks: &Marks,
) -> bool {
    let response = match hover {
        Some(response) => response.clone(),
        None => ui.interact(rect, ui.scope_id().with(("res-line", &version.id)), Sense::click()),
    };
    // 能装进当前实例的那几行描边用主题色，扫一眼就知道该点哪几行
    let border = if marks.matched_game.is_some() {
        theme::accent_fill()
    } else {
        theme::BORDER
    };
    let hot = theme::hover_t(ui.ctx(), response.id.with("hover"), response.hovered());
    if hover.is_some() {
        let fill = theme::hover_fill(theme::card_fill(), theme::CARD_HOVER, hot);
        ui.painter().rect_filled(rect, CornerRadius::same(theme::RADIUS_CARD), fill);
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(theme::RADIUS_CARD),
            Stroke::new(1.0, border),
            StrokeKind::Inside,
        );
    } else if hot > 0.0 {
        // 分组里的行：整张卡片已经铺好了白底，这里只把指针下那一行点亮。
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(theme::RADIUS_CONTROL),
            theme::hover_fill(egui::Color32::TRANSPARENT, theme::CARD_HOVER, hot),
        );
        if marks.matched_game.is_some() {
            ui.painter().rect_stroke(
                rect,
                CornerRadius::same(theme::RADIUS_CONTROL),
                Stroke::new(1.0, border),
                StrokeKind::Inside,
            );
        }
    } else if marks.matched_game.is_some() {
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(theme::RADIUS_CONTROL),
            Stroke::new(1.0, border),
            StrokeKind::Inside,
        );
    }
    let inner = rect.shrink2(Vec2::new(14.0, 8.0));
    let left_width = (inner.width() - 92.0).max(60.0);

    // 标记先算出来，标题的可用宽度得把它们扣掉——
    // 否则 Sodium 那种长版本号会把标记直接顶出卡片
    let mut badges: Vec<(String, Color32, Color32)> = Vec::new();
    if marks.pinned {
        badges.push((
            PINNED_LABEL.to_string(),
            theme::accent_soft(),
            theme::accent_strong(),
        ));
    }
    let badge_total: f32 = badges
        .iter()
        .map(|(text, _, _)| badge_width(ui, text) + BADGE_GAP)
        .sum();

    // 第一行：版本号（作者起的名字常为空，有就放后面）
    let title = if version.name.trim().is_empty() {
        version.version_number.clone()
    } else {
        format!("{}　{}", version.version_number, version.name.trim())
    };
    let galley = elide(
        ui,
        &title,
        FontId::new(12.5, egui::FontFamily::Proportional),
        theme::TEXT,
        (left_width - badge_total).max(40.0),
    );
    let title_width = galley.size().x;
    let title_center_y = inner.top() + galley.size().y / 2.0;
    ui.painter()
        .galley(egui::pos2(inner.left(), inner.top()), galley, theme::TEXT);

    // 标记跟在标题右边、与它垂直居中
    if !badges.is_empty() {
        let mut x = inner.left() + title_width + BADGE_GAP;
        for (text, fill, color) in badges {
            let width = badge(
                ui,
                x,
                title_center_y,
                &text,
                fill,
                color,
                inner.right() - 92.0,
            );
            if width == 0.0 {
                break;
            }
            x += width + BADGE_GAP;
        }
    }

    // 第二行：游戏版本 + 加载器 + 日期 + 下载量
    let mut meta = Vec::new();
    if let Some(first) = version.game_versions.first() {
        let more = version.game_versions.len();
        meta.push(if more > 1 {
            format!("{} 等 {} 个版本", first, more)
        } else {
            first.clone()
        });
    }
    for l in &version.loaders {
        if let Some(kind) = LoaderKind::from_id(l) {
            meta.push(kind.label().to_string());
        }
    }
    if !version.date.is_empty() {
        meta.push(version.date.clone());
    }
    meta.push(format!(
        "↓ {}",
        aicraft_core::modrinth::count_text(version.downloads)
    ));
    let galley = elide(
        ui,
        &meta.join("　·　"),
        FontId::proportional(10.5),
        theme::TEXT_FAINT,
        left_width,
    );
    ui.painter().galley(
        egui::pos2(inner.left(), inner.top() + 20.0),
        galley,
        theme::TEXT_FAINT,
    );

    // 右侧按钮
    let enabled = can_install && version.file.is_some();
    let button_rect = egui::Rect::from_min_size(
        egui::pos2(inner.right() - 78.0, rect.center().y - 13.0),
        Vec2::new(78.0, 26.0),
    );
    let button_resp = ui.interact(
        button_rect,
        ui.scope_id().with(("res-version", &version.id)),
        Sense::click(),
    );
    let hot = theme::hover_t(
        ui.ctx(),
        button_resp.id.with("hover"),
        button_resp.hovered() && enabled,
    );
    let fill = if !enabled {
        theme::BORDER
    } else {
        theme::hover_fill(theme::accent_fill(), theme::accent_strong(), hot)
    };
    ui.painter()
        .rect_filled(button_rect, CornerRadius::same(theme::RADIUS_CHIP), fill);
    ui.painter().text(
        button_rect.center(),
        Align2::CENTER_CENTER,
        if version.file.is_some() {
            "下载"
        } else {
            "无文件"
        },
        FontId::proportional(11.5),
        if enabled {
            theme::accent_ink()
        } else {
            theme::TEXT_FAINT
        },
    );
    if button_resp.hovered() && enabled {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    button_resp.clicked() && enabled
}

/// 最新那一版声明了哪些必需前置。
///
/// 只看第一条（Modrinth 按发布时间倒序给，第一条就是最新版）：玩家打开详情页
/// 十有八九是冲着它来的，把几十个版本的依赖并起来反而没人看得懂。只写了版本 id、
/// 没有 project id 的那几条跳不过去，这里直接丢掉。
pub fn required_ids(versions: &[ModVersion]) -> Vec<String> {
    let Some(version) = versions.first() else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for dep in &version.dependencies {
        if dep.kind != DependencyKind::Required {
            continue;
        }
        let Some(id) = dep.project_id.as_ref() else {
            continue;
        };
        if !out.iter().any(|seen| seen == id) {
            out.push(id.clone());
        }
    }
    out
}

/// 两个名字是不是指同一个模组。
///
/// 只求「八成准」：统一小写、去掉 `.jar` / `.jar.disabled`、把 `_` 当成 `-`，
/// 然后比全文；文件名常是 `<id>-<加载器>-<版本>.jar`，所以前缀后面紧跟一个
/// `-` 也算——但只认这种带分隔符的前缀，否则 `sodium` 会把 `sodium-extra`
/// 也认成「已经装过」，玩家就不去下真正缺的那个了。
pub(crate) fn same_mod(a: &str, b: &str) -> bool {
    let norm = |text: &str| -> String {
        let lower = text.trim().to_ascii_lowercase();
        let stem = lower
            .strip_suffix(".jar.disabled")
            .or_else(|| lower.strip_suffix(".jar"))
            .unwrap_or(&lower);
        // 我们自己落盘时会加一层 `[中文名]`（见 `titled_filename`），
        // 不剥掉的话 `[钠]sodium.jar` 和 `sodium` 就永远对不上。
        let stem = match (stem.starts_with('['), stem.find(']')) {
            (true, Some(end)) => &stem[end + 1..],
            _ => stem,
        };
        stem.replace('_', "-").trim_matches('-').to_string()
    };
    let (a, b) = (norm(a), norm(b));
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a == b || follows(&a, &b) || follows(&b, &a)
}

/// `long` 是不是 `short` 后面接了「加载器名」或「版本号」。
///
/// 只看有没有分隔符不够：`sodium-extra-1.0.jar` 也是 `sodium-` 开头，可它是另一个
/// 模组。真正会跟着 id 的那两段是加载器（`sodium-fabric-0.6.0.jar`）和版本号
/// （`fabric-api-0.92.jar`），其余的当没看见。
fn follows(short: &str, long: &str) -> bool {
    let Some(rest) = long.strip_prefix(short).and_then(|r| r.strip_prefix('-')) else {
        return false;
    };
    let first = rest.split('-').next().unwrap_or_default();
    matches!(first, "fabric" | "forge" | "neoforge" | "quilt")
        || first.starts_with(|c: char| c.is_ascii_digit())
}

/// 这段正文值不值得给一颗展开箭头。
///
/// 只有一行、而且一行放得下的介绍，收起来就是全文 —— 箭头点下去什么都不会变，
/// 玩家只会以为坏了。所以单行且不长的就不画箭头，直接当正文显示。
fn body_needs_arrow(body: &str) -> bool {
    let body = body.trim();
    if body.is_empty() {
        return false;
    }
    // 60 个字符在正文那一档字号（11.5）下差不多就是一行放得下的量。
    body.lines().count() > 1 || body.chars().count() > 60
}

/// 简介展开进度 `t` 这一刻，简介槽该露出多高。
///
/// 收起态（`t = 0`）是全文第一行的高度，完全展开（`t = 1`）是限高后的全文高度；
/// 中间线性过渡。文字始终钉在槽顶，变的只是裁剪框露出的行数：像从上往下
/// 拉开帷幕，而不是把正文往上推。
fn intro_visible_height(t: f32, first_line_h: f32, full_h: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let first_line_h = first_line_h.max(0.0);
    let full_h = full_h.max(first_line_h);
    first_line_h + (full_h - first_line_h) * t
}

/// 「前置模组」那一块：一行一个，前面是图标、右边是名字，整行可点。
///
/// 只画最新那一版声明为必需的那些（见 [`DetailView::required_ids`]）：
/// 可选前置与内嵌的都不算「缺了跑不起来」，摆在下载页上只会让人以为装错了。
///
/// 点整行而不是挂一颗「去下载」：这几十个版本点哪个都由详情页决定，
/// 玩家在这里真正想知道的只是「还差谁」，点进去挑版本是下一步的事。
fn required_card(
    ui: &mut egui::Ui,
    view: &DetailView,
    icons: &mut icons::Cache,
) -> Option<Action> {
    if view.required.is_empty() {
        return None;
    }
    let mut picked = None;
    theme::card().show(ui, |ui| {
        // 卡片按内容撑宽，只有两行短字时会缩成一小块，右边空出来跟上下
        // 那两张对不齐。撑到整行宽，边框才和详情抬头、版本分组落在一条线上。
        ui.set_min_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new("前置模组").size(13.0).strong());
            ui.add_space(6.0);
            ui.label(
                RichText::new(format!("{} 个", view.required.len()))
                    .size(10.5)
                    .color(theme::TEXT_FAINT),
            );
        });
        ui.add_space(4.0);
        for row in &view.required {
            if let Some(action) = required_row(ui, row, icons) {
                picked = Some(action);
            }
        }
    });
    ui.add_space(10.0);
    picked
}

/// 前置列表里的一行：图标 + 名字。整行可点，点了进那个模组的详情页。
///
/// 名字优先用百科给的中文名 —— 和搜索结果、详情抬头是同一套叫法，
/// 玩家在列表里看到「钠」，点进去标题也是「钠」，不会以为是两个模组。
fn required_row(
    ui: &mut egui::Ui,
    row: &RequiredMod,
    icons: &mut icons::Cache,
) -> Option<Action> {
    /// 一行的高度与图标边长。比搜索结果那行（82 / 52）小一号：
    /// 这里只是「还差谁」的清单，不是能挑版本的主列表。
    const ROW_HERE: f32 = 32.0;
    const ICON_HERE: f32 = 22.0;

    let (slot, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_HERE), Sense::click());
    let rect = slot.shrink2(Vec2::new(0.0, 1.0));
    let hot = theme::hover_t(ui.ctx(), response.id.with("hover"), response.hovered());
    if hot > 0.0 {
        // 悬停才铺底色：一排一模一样的浅色条子会把卡片压得很重。
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(theme::RADIUS_CONTROL),
            theme::hover_fill(egui::Color32::TRANSPARENT, theme::CARD_HOVER, hot),
        );
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    let inner = rect.shrink2(Vec2::new(6.0, 0.0));
    let icon_rect = egui::Rect::from_min_size(
        egui::pos2(inner.left(), inner.center().y - ICON_HERE / 2.0),
        Vec2::splat(ICON_HERE),
    );
    // 没下回来的先画一块灰底，别留黑洞：空一块会让整行像没加载完。
    match icons.texture(&row.id) {
        Some(texture) => {
            egui::Image::from_texture(texture)
                .corner_radius(CornerRadius::same(theme::RADIUS_CHIP))
                .paint_at(ui, icon_rect);
        }
        None => {
            ui.painter().rect_filled(
                icon_rect,
                CornerRadius::same(theme::RADIUS_CHIP),
                theme::BG_BOTTOM,
            );
            ui.painter().rect_stroke(
                icon_rect,
                CornerRadius::same(theme::RADIUS_CHIP),
                Stroke::new(1.0, theme::BORDER),
                StrokeKind::Inside,
            );
        }
    }
    icons.want(&row.id, row.icon_url.as_deref());

    let text_left = icon_rect.right() + 9.0;
    let mut room_right = inner.right();
    if row.installed {
        let galley = ui.painter().layout_no_wrap(
            "实例中已存在".to_string(),
            FontId::proportional(10.5),
            theme::TEXT_FAINT,
        );
        let width = galley.size().x;
        let pos = egui::pos2(
            room_right - width,
            inner.center().y - galley.size().y / 2.0,
        );
        ui.painter().galley(pos, galley, theme::TEXT_FAINT);
        room_right -= width + 10.0;
    }

    // 名字：有中文名就中文在前、英文原名小一号跟在后面 —— 和搜索结果那行
    // 同一套排法。中文社区里叫「钠」，可作者在 CurseForge、GitHub、Discord
    // 上写的都是 Sodium；只留一个，玩家换个地方就认不出来了。
    let room = (room_right - text_left).max(40.0);
    let chinese = aicraft_core::modzh::chinese_name(&row.slug);
    let english = row.title.clone().unwrap_or_else(|| row.id.clone());
    let name = chinese.map(str::to_string).unwrap_or_else(|| english.clone());
    let galley = elide(
        ui,
        &name,
        FontId::proportional(12.5),
        theme::TEXT,
        room,
    );
    let pos = egui::pos2(
        text_left,
        inner.center().y - galley.size().y / 2.0,
    );
    let used = galley.size().x;
    ui.painter().galley(pos, galley, theme::TEXT);
    // 英文名只在「确实有中文名」时补：没有中文名时前面那个就是英文名，
    // 再画一遍等于同一句话写两次。
    if chinese.is_some() && english != name {
        let room = (room - used - 8.0).max(0.0);
        // 太窄就不画了：挤成两三个字母再加省略号，反而比不显示更碍眼。
        if room > 24.0 {
            let en = elide(
                ui,
                &english,
                FontId::proportional(11.0),
                theme::TEXT_FAINT,
                room,
            );
            let en_y = inner.center().y - en.size().y / 2.0;
            ui.painter().galley(
                egui::pos2(text_left + used + 8.0, en_y),
                en,
                theme::TEXT_FAINT,
            );
        }
    }

    response
        .clicked()
        .then(|| Action::OpenDetail(row.id.clone(), name))
}

/// 只排一行、超宽用 `…` 收尾的文字。
///
/// `painter().text(...)` 是「有多少画多少」，长描述会直接冲出卡片。
/// 这里走 `LayoutJob` 的 `max_rows = 1`，让排版自己把尾巴吃掉。
fn elide(
    ui: &egui::Ui,
    text: &str,
    font: FontId,
    color: Color32,
    max_width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::single_section(
        text.to_string(),
        egui::TextFormat {
            font_id: font,
            color,
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping {
        max_width,
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    ui.painter().layout_job(job)
}

/// 一个结果卡片。整张卡片可点，点了就进详情页——装哪个版本由详情页决定，
/// 列表里只有「一长串版本，猜哪个能装」的信息量，放手让玩家在那儿选。
fn row(ui: &mut egui::Ui, hit: &ModHit, icons: &mut icons::Cache) -> bool {
    let (slot, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_H), Sense::click());
    let rect = slot.shrink2(Vec2::new(0.0, 1.5));
    // 悬停时整张卡片在 120ms 里从白底淡到浅灰，而不是一帧跳过去。
    let hot = theme::hover_t(ui.ctx(), response.id.with("hover"), response.hovered());
    let fill = theme::hover_fill(theme::card_fill(), theme::CARD_HOVER, hot);
    ui.painter().rect_filled(rect, CornerRadius::same(theme::RADIUS_CARD), fill);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(theme::RADIUS_CARD),
        Stroke::new(1.0, theme::BORDER),
        StrokeKind::Inside,
    );

    let inner = rect.shrink2(Vec2::new(14.0, 10.0));

    // 左边的图标。没下回来的先画一块灰底，别留黑洞——
    // 空一块会让整行看起来像没加载完，灰块至少说明「这里会有图」。
    let icon_rect = egui::Rect::from_min_size(
        egui::pos2(inner.left(), inner.center().y - ICON_SIZE / 2.0),
        Vec2::splat(ICON_SIZE),
    );
    match icons.texture(&hit.id) {
        Some(texture) => {
            // 走 `Image` 而不是 `painter().image`：只有前者会按 `corner_radius`
            // 把四角裁圆（内部是把 uv 之外的像素丢弃，不是真的加个遮罩）。
            egui::Image::from_texture(texture)
                .corner_radius(ICON_ROUNDING)
                .paint_at(ui, icon_rect);
        }
        None => {
            ui.painter().rect_filled(
                icon_rect,
                CornerRadius::same(ICON_ROUNDING),
                theme::BG_BOTTOM,
            );
            ui.painter().rect_stroke(
                icon_rect,
                CornerRadius::same(ICON_ROUNDING),
                Stroke::new(1.0, theme::BORDER),
                StrokeKind::Inside,
            );
        }
    }
    // 登记这张图（已经有的不会再排一次）
    icons.want(&hit.id, hit.icon_url.as_deref());

    // 文字从图标右边开始
    let inner =
        egui::Rect::from_min_max(egui::pos2(icon_rect.right() + 12.0, inner.top()), inner.max);

    // 没有右下角按钮了，整行宽度都留给文字；只留一点右边距
    let text_width = (inner.width() - 8.0).max(40.0);

    // 标题行：名字 + 作者
    //
    // 名字太长（有模组就叫一长串）会把作者顶出卡片右边，所以同样只给一行，
    // 超了就用 `…` 收尾。
    // 百科那边给了中文名的，标题就用中文名 —— 中文社区里叫的是这个名字，
    // 搜「机械动力」的人多半不认得 Create。英文名跟在后面，小一号、淡一点，
    // 认不出中文名时还能对上号。
    let title_font = FontId::new(13.5, egui::FontFamily::Proportional);
    let chinese = aicraft_core::modzh::chinese_name(&hit.slug);
    let title = elide(
        ui,
        chinese.unwrap_or(hit.title.as_str()),
        title_font.clone(),
        theme::TEXT,
        text_width,
    );
    ui.painter().galley(inner.left_top(), title.clone(), theme::TEXT);
    let mut used = title.size().x;
    if chinese.is_some() {
        let room = (text_width - used - 8.0).max(0.0);
        if room > 24.0 {
            let en = elide(
                ui,
                &hit.title,
                FontId::proportional(11.0),
                theme::TEXT_FAINT,
                room,
            );
            let width = en.size().x;
            ui.painter().galley(
                egui::pos2(inner.left() + used + 8.0, inner.top() + 1.0),
                en,
                theme::TEXT_FAINT,
            );
            used += 8.0 + width;
        }
    }
    if !hit.author.is_empty() && used + 8.0 < text_width {
        let room = text_width - used - 8.0;
        let author = elide(
            ui,
            &format!("by {}", hit.author),
            FontId::proportional(11.0),
            theme::TEXT_FAINT,
            room,
        );
        ui.painter().galley(
            egui::pos2(inner.left() + used + 8.0, inner.top() + 1.0),
            author,
            theme::TEXT_FAINT,
        );
    }

    // 描述：一行，超宽用 `…` 收尾
    //
    // `layout_no_wrap` 不换行也不截断，长描述会直接画出卡片外、压到右边的
    // 「下载」按钮下面。这里改成限宽 + 只排一行。
    let description = elide(
        ui,
        &hit.description,
        FontId::proportional(11.5),
        theme::TEXT_WEAK,
        text_width,
    );
    ui.painter().galley(
        egui::pos2(inner.left(), inner.top() + 21.0),
        description,
        theme::TEXT_WEAK,
    );

    // 底行：加载器标签 + 下载量 + 支持的最新版本
    let mut x = inner.left();
    let bottom = inner.bottom() - 4.0;
    for loader in &hit.loaders {
        if let Some(kind) = LoaderKind::from_id(loader) {
            // 只有字：底排常常要并排三四个标签，8px 的徽记比字还抢眼，
            // 一列扫下来像一串小印章。颜色照样能把它们分开。
            let style = theme::loader_chip(Some(kind));
            let font = FontId::new(10.0, egui::FontFamily::Proportional);
            let galley = ui
                .painter()
                .layout_no_wrap(kind.label().to_string(), font, style.text);
            let size = galley.size() + Vec2::new(10.0, 2.0);
            let chip_rect = egui::Rect::from_min_size(egui::pos2(x, bottom - size.y), size);
            ui.painter()
                .rect_filled(chip_rect, CornerRadius::same(theme::RADIUS_CHIP), style.fill);
            ui.painter().galley(
                egui::pos2(
                    chip_rect.center().x - galley.size().x / 2.0,
                    bottom - size.y + 1.0,
                ),
                galley,
                style.text,
            );
            x += size.x + 4.0;
        }
    }
    let text = format!(
        "↓ {}   支持 {}",
        hit.downloads_text(),
        hit.versions
            .first()
            .cloned()
            .unwrap_or_else(|| "?".to_string())
    );
    // 这一行也可能长过卡片（下载量 + 版本号），同样只留一行、画到按钮前为止
    let room = (inner.left() + text_width - x - 4.0).max(0.0);
    if room > 24.0 {
        let galley = elide(
            ui,
            &text,
            FontId::proportional(10.5),
            theme::TEXT_FAINT,
            room,
        );
        let height = galley.size().y;
        ui.painter().galley(
            egui::pos2(x + 4.0, bottom - height),
            galley,
            theme::TEXT_FAINT,
        );
    }

    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response.clicked()
}

/// 「版本筛选」下拉里能选的游戏版本。
///
/// 列的是官方清单里的**全部正式版**，不是本机装过的那些：玩家想给还没装的
/// 版本挑模组（先囤着、或者准备装完就上），是很正当的用法，只列装过的会
/// 把他堵在这里。快照和远古版不进这份表 —— 那上百个版本会把下拉拉成一条
/// 望不到头的长卷，真要筛它们就点框里的版本号手打。
///
/// 清单还没拉回来（或者拉失败）时退回本机装过的那些：下拉空着比少几个选项
/// 更让人困惑，至少还能干点活。
fn official_versions(releases: &[crate::versions::Entry], instances: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for entry in releases {
        if entry.kind == "release" && !out.contains(&entry.id) {
            out.push(entry.id.clone());
        }
    }
    if out.is_empty() {
        return game_version_choices(instances);
    }
    newest_first(&mut out);
    out
}

/// 版本号从新到旧排：`1.21.1` 要排在 `1.9.4` 前面，同一基础版本下正式版排在
/// 预发布（`rc` / `pre` / …）前面。比较规则见 `version_key`。
///
/// 官方正式版下拉、本机装过的兜底、详情页的版本分组共用这一套排法。
fn newest_first(out: &mut [String]) {
    out.sort_by_key(|v| std::cmp::Reverse(version_key(v)));
}

/// 兜底的那份：本机已经装过的版本号。
///
/// 只在官方清单拿不到的时候用（见 `official_versions`）。
fn game_version_choices(instances: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in instances {
        // 实例名常带加载器后缀（`1.21.1-Fabric`），把前面那段版本号取出来
        let version = name.split(['-', ' ']).next().unwrap_or(name).to_string();
        if version.chars().next().is_some_and(|c| c.is_ascii_digit()) && !out.contains(&version) {
            out.push(version);
        }
    }
    newest_first(&mut out);
    out
}

/// 版本号排序用的键：越大越新。
///
/// 按字段顺序比较（`#[derive(Ord)]` 就够）：
/// 1. `class`：现代数字版本号（`1.21.1`、`26.4.1-rc-1`）为 1；远古 alpha/beta、
///    周快照（`25w46a`）与其它非数字开头的写法为 0，统一排在所有现代版本之后
///    （见 `legacy_key` 的取舍）。
/// 2. `base`：点分数字段（去掉末尾的 0，`1.21.0` 与 `1.21` 算同一基础版本）；
///    `26.4.1` > `26.4`、`1.21.1` > `1.21` > `1.9.4` 都靠它按数值比。
/// 3. `stage`：同一基础版本下，正式版 > rc > pre > beta > alpha > snapshot
///    > dev > 未知后缀；正式版永远排在同版本的任何预发布前面。
/// 4. `stage_num`：同阶段的序号，`rc-2` > `rc-1` > `rc`（没写序号当 0）。
/// 5. `extra`：未知/装饰性后缀与多余片段，只用来让顺序确定（字典序），
///    不影响「正式版在预发布前」；如 `1.20.1-Fabric` 的 `fabric`。
///
/// 规则是给 Minecraft 游戏版本号（Modrinth 的游戏版本标签、官方清单）用的，
/// 不是完整 SemVer：不处理 `~`/`^` 之类范围符；`+` 之后视为构建元数据忽略。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct VersionKey {
    class: u8,
    base: Vec<u64>,
    stage: Stage,
    stage_num: u64,
    extra: Vec<String>,
}

/// 预发布阶段，声明顺序就是优先级（越大越新）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    /// 未知或装饰性后缀（如实例名带上的 `-Fabric`）：排在所有已知阶段之后。
    Other,
    /// 开发构建（`dev` / `nightly`）。
    Dev,
    /// 快照与实验性构建（`snapshot` / `snap` / `experimental` / `exp`）。
    Snapshot,
    Alpha,
    Beta,
    Pre,
    Rc,
    Release,
}

/// 远古/非语义化版本在 `class = 0` 里的分档（越大越新）。
const LEGACY_RD: u64 = 1;
const LEGACY_INF: u64 = 2;
const LEGACY_CLASSIC: u64 = 3;
const LEGACY_ALPHA: u64 = 4;
const LEGACY_BETA: u64 = 5;
const LEGACY_SNAPSHOT: u64 = 6;

/// 版本号排序键：把游戏版本号拆成「基础数字段 + 预发布阶段 + 阶段序号 + 兜底后缀」。
///
/// 旧的写法把 `-` 和 `.` 一样当数字分隔符、非数字段记 0，于是
/// `26.4.1-rc-1` 变成 `[26, 4, 1, 0, 1]`，比正式版 `[26, 4, 1]` 多出一截 0/1，
/// 反而被排到正式版前面；`rc`/`pre`/`beta` 之间也分不出先后。
fn version_key(text: &str) -> VersionKey {
    let lower = text.trim().to_ascii_lowercase();
    // `+` 之后是构建元数据（SemVer 里不参与优先级），直接忽略。
    let core = lower.split('+').next().unwrap_or("");
    // 周快照 `25w46a`：开头是年份而不是版本段，单独走远古/快照通道。
    if let Some(key) = weekly_snapshot_key(core) {
        return key;
    }
    let bytes = core.as_bytes();
    let mut base: Vec<u64> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            break;
        }
        base.push(core[start..i].parse::<u64>().unwrap_or(u64::MAX));
        // 只有「点后面还跟着数字」才算下一段；否则停在这里，剩余部分归后缀。
        if i + 1 < bytes.len() && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit() {
            i += 1;
        } else {
            break;
        }
    }
    if base.is_empty() {
        return legacy_key(core);
    }
    // 末尾的 0 不改变基础版本：1.21.0 与 1.21 同属一个基础版本，
    // 这样 1.21 正式版才能压过 1.21.0-rc1。
    while base.len() > 1 && base.last() == Some(&0) {
        base.pop();
    }
    let (stage, stage_num, extra) = parse_stage(&core[i..]);
    VersionKey {
        class: 1,
        base,
        stage,
        stage_num,
        extra,
    }
}

/// 周快照（`25w46a`、`12w01a`、`24w14potato`）的键。
///
/// 这类版本开头是两位年份而不是主版本号；若照普通数字版本解析，
/// `12w01a` 会被当成主版本 12 排到 `1.21` 前面。这里把它们归到
/// `class = 0`（排在所有现代版本之后），档内按年份、周次、后缀字母
/// （`a` < `b`）比，顺序仍然确定。
fn weekly_snapshot_key(core: &str) -> Option<VersionKey> {
    let bytes = core.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 || i >= bytes.len() || bytes[i] != b'w' {
        return None;
    }
    let year = core[..i].parse::<u64>().ok()?;
    let week_start = i + 1;
    let mut j = week_start;
    while j < bytes.len() && bytes[j].is_ascii_digit() {
        j += 1;
    }
    if j == week_start {
        return None;
    }
    let week = core[week_start..j].parse::<u64>().ok()?;
    let rest = &core[j..];
    let mut base = vec![LEGACY_SNAPSHOT, year, week];
    let mut extra = Vec::new();
    if rest.len() == 1 && rest.as_bytes()[0].is_ascii_alphabetic() {
        // 同周内的 a / b / c…：字母越靠后越新。
        base.push(u64::from(rest.as_bytes()[0] - b'a' + 1));
    } else if !rest.is_empty() {
        // `24w14potato`、`23w13a_or_b` 这类特殊周快照：后缀只用来定次序。
        extra.push(rest.to_string());
    }
    Some(VersionKey {
        class: 0,
        base,
        stage: Stage::Release,
        stage_num: 0,
        extra,
    })
}

/// 非数字开头的版本（`b1.7.3`、`a1.2.6`、`c0.30_01c`、`inf-20100618`、`rd-132211`、`未知版本`）。
///
/// 取舍：这些版本没有现代「主.次.补丁」语义，统一归到 `class = 0`（排在所有现代
/// 数字版本之后），档内按 `rd < inf < c < a < b < 周快照 < 其它` 分档，再按
/// 剩余部分里出现的数字逐段比。好处是 `b1.7.3 > a1.2.6`、`inf > rd` 这类
/// 直觉顺序成立，且 `12w01a` 不会被当成主版本号 12 跑到 `1.21` 前面；
/// 代价是旧快照与远古版本不会插到对应的现代版本旁边（它们本来也不会和现代
/// 正式版同屏比较：官方下拉只要 `kind == "release"`）。
fn legacy_key(core: &str) -> VersionKey {
    let prefix: String = core.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    let rest = &core[prefix.len()..];
    let rank = match prefix.as_str() {
        "rd" => LEGACY_RD,
        "inf" => LEGACY_INF,
        "c" => LEGACY_CLASSIC,
        "a" => LEGACY_ALPHA,
        "b" => LEGACY_BETA,
        _ => 0,
    };
    let mut base = vec![rank];
    for part in rest
        .split(|c: char| !c.is_ascii_digit())
        .filter(|p| !p.is_empty())
    {
        if let Ok(n) = part.parse::<u64>() {
            base.push(n);
        }
    }
    // 数字段之后还拖着字母的（如 `c0.30_01c` 结尾的 c）：用原文兜底定次序。
    let extra = if rest.chars().any(|c| c.is_ascii_alphabetic()) {
        vec![core.to_string()]
    } else {
        Vec::new()
    };
    VersionKey {
        class: 0,
        base,
        stage: Stage::Release,
        stage_num: 0,
        extra,
    }
}

/// 阶段词到阶段的映射（不区分大小写，调用前已转小写）。
fn stage_word(word: &str) -> Option<Stage> {
    match word {
        "rc" | "releasecandidate" => Some(Stage::Rc),
        "release" => Some(Stage::Release),
        "pre" | "prerelease" | "preview" => Some(Stage::Pre),
        "beta" => Some(Stage::Beta),
        "alpha" => Some(Stage::Alpha),
        "snapshot" | "snap" | "experimental" | "exp" => Some(Stage::Snapshot),
        "dev" | "nightly" => Some(Stage::Dev),
        _ => None,
    }
}

/// 解析基础版本后面的后缀：`-rc-1`、`pre2`、`-snapshot-1`、`-Fabric` …
///
/// 返回 `(阶段, 阶段序号, 其余片段)`。规则：
/// - 阶段词不区分大小写：release / rc（也认 `release-candidate` 与
///   `releasecandidate`）、pre / prerelease / preview、beta、alpha、
///   snapshot / snap / experimental / exp、dev / nightly；不在表里的词只进
///   `extra`，阶段记为 `Other`（永远低于正式版）。
/// - 阶段词后面紧跟的数字（`rc1`）或下一个纯数字片段（`rc-1`）是阶段序号；
///   没写序号当 0（所以 `rc` < `rc-1` < `rc-2`）。
/// - 其余片段（`pre-release-1` 里的 `release`、`rc-1-hotfix` 里的 `hotfix`）
///   原样收进 `extra`，只在前面全相等时用来定次序。
fn parse_stage(suffix: &str) -> (Stage, u64, Vec<String>) {
    let tokens: Vec<String> = suffix
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(|t| t.to_ascii_lowercase())
        .collect();
    let mut stage: Option<Stage> = None;
    let mut num: Option<u64> = None;
    let mut extra: Vec<String> = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let tok = &tokens[i];
        let word_len = tok.bytes().take_while(|b| b.is_ascii_alphabetic()).count();
        let word = &tok[..word_len];
        let rest = &tok[word_len..];
        let digit_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        let inline_num = if digit_len > 0 {
            rest[..digit_len].parse::<u64>().ok()
        } else {
            None
        };
        let tail = &rest[digit_len..];
        if word.is_empty() {
            // 纯数字片段（`rc-1` 里的 1）：阶段已定且还没序号时作为阶段序号。
            match (stage.is_some(), num, inline_num) {
                (true, None, Some(n)) => num = Some(n),
                _ => extra.push(tok.clone()),
            }
            i += 1;
            continue;
        }
        if stage.is_none() {
            let next_is_candidate = tokens
                .get(i + 1)
                .is_some_and(|next| next.starts_with("candidate"));
            let found = if word == "release" && next_is_candidate {
                Some(Stage::Rc)
            } else {
                stage_word(word)
            };
            if let Some(st) = found {
                stage = Some(st);
                if inline_num.is_some() {
                    num = inline_num;
                }
                if word == "release" && next_is_candidate {
                    // 跳过 `candidate`；`release-candidate-1` 的 1 在下一个片段里，
                    // `release-candidate1` 的 1 紧跟在这个片段后面。
                    let next = &tokens[i + 1];
                    let cand_rest = &next["candidate".len()..];
                    let cand_digits = cand_rest.bytes().take_while(|b| b.is_ascii_digit()).count();
                    if num.is_none() && cand_digits > 0 {
                        num = cand_rest[..cand_digits].parse::<u64>().ok();
                    }
                    if cand_rest.len() > cand_digits {
                        extra.push(cand_rest[cand_digits..].to_string());
                    }
                    i += 2;
                } else {
                    i += 1;
                }
                if !tail.is_empty() {
                    extra.push(tail.to_string());
                }
                continue;
            }
        }
        // 不认识/已定阶段后的片段：带数字的首个片段也可当阶段序号。
        if stage.is_some() && num.is_none() && inline_num.is_some() {
            num = inline_num;
            if !tail.is_empty() {
                extra.push(tail.to_string());
            }
        } else {
            extra.push(tok.clone());
        }
        i += 1;
    }
    // 后缀里一个片段都没有（`1.20.1`、`26.4`）就是正式版；
    // 有后缀但认不出阶段词的（`-Fabric`）才算 Other。
    let stage = stage.unwrap_or(if tokens.is_empty() {
        Stage::Release
    } else {
        Stage::Other
    });
    (stage, num.unwrap_or(0), extra)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_group_grows_from_head_height_to_full_body() {
        // 收起时只有表头那一条：卡片不该给收起的分组留出看不见的身子。
        assert_eq!(group_height(0.0, 4), GROUP_HEAD_H);
        // 展开时正好是表头 + 四行 + 底部那块留白。
        assert_eq!(
            group_height(1.0, 4),
            GROUP_HEAD_H + GROUP_ROW_H * 4.0 + GROUP_PAD_H
        );
        // 走到一半，长出来一半 —— 这就是「拉」的手感，不是先整块画好再淡入。
        let half = group_height(0.5, 4);
        assert!(half > GROUP_HEAD_H);
        assert!(half < group_height(1.0, 4));
        // 越界的进度夹在两头，不会长过头或缩成负高。
        assert_eq!(group_height(-3.0, 4), GROUP_HEAD_H);
        assert_eq!(group_height(9.0, 4), group_height(1.0, 4));
    }

    #[test]
    fn the_group_arrow_turns_a_quarter_circle_while_opening() {
        let center = egui::pos2(100.0, 50.0);
        // 收起：尖端在中心右侧，短边在左边上下 —— 朝右的三角形。
        let shut = group_tri_points(center, 0.0);
        let tip = shut.iter().cloned().fold(shut[1], |a, b| {
            if (a.x - center.x).abs() > (b.x - center.x).abs() { a } else { b }
        });
        assert!(tip.x > center.x, "收起时尖端该朝右");
        // 展开：尖端转到中心下方，朝下的三角形。
        let open = group_tri_points(center, 1.0);
        let tip = open.iter().cloned().fold(open[1], |a, b| {
            if (a.y - center.y).abs() > (b.y - center.y).abs() { a } else { b }
        });
        assert!(tip.y > center.y, "展开时尖端该朝下");
        // 两头都是同一个形状转过去的：三个点离中心的距离一个不差。
        let dist = |p: egui::Pos2| (p - center).length();
        assert!((dist(shut[1]) - dist(open[1])).abs() < 1e-3);
    }

    #[test]
    fn a_collapsed_header_does_not_poke_square_corners_through_the_card() {
        // 收起时表头就是卡片的下边缘：四角都得是圆的，
        // 否则指针一放上去就从卡片圆角里探出两个直角。
        let card = theme::RADIUS_CARD;
        let shut = head_hover_corners(false);
        assert_eq!(shut.nw, card);
        assert_eq!(shut.ne, card);
        assert_eq!(shut.sw, card, "收起时左下角必须是圆的");
        assert_eq!(shut.se, card, "收起时右下角必须是圆的");

        // 展开时下沿接着版本行，方角才对 —— 圆角会在中间凹出一块。
        let shown = head_hover_corners(true);
        assert_eq!((shown.nw, shown.ne), (card, card));
        assert_eq!((shown.sw, shown.se), (0, 0));
    }

    /// 造一条官方清单里的版本。
    fn entry(id: &str, kind: &str) -> crate::versions::Entry {
        crate::versions::Entry {
            id: id.to_string(),
            kind: kind.to_string(),
            time: String::new(),
        }
    }

    /// 版本筛选列的是官方全部正式版，不是「本机装过的那几个」。
    #[test]
    fn the_version_filter_lists_every_official_release() {
        let releases = vec![
            entry("26.3", "release"),
            entry("26.4-pre1", "snapshot"),
            entry("1.21.7", "release"),
            entry("rd-132211", "old_alpha"),
            entry("1.9.4", "release"),
        ];
        let instances = vec!["1.20.1-Fabric".to_string()];
        assert_eq!(
            official_versions(&releases, &instances),
            vec![
                "26.3".to_string(),
                "1.21.7".to_string(),
                "1.9.4".to_string(),
            ],
            "只留正式版，并按版本号从新到旧排；快照和远古版不进下拉"
        );
    }

    /// 清单还没到（或拉失败）时退回本机装过的那些，下拉不能空着。
    #[test]
    fn without_a_manifest_the_filter_falls_back_to_local_instances() {
        let instances = vec!["1.20.1-Fabric".to_string(), "1.21.1".to_string()];
        assert_eq!(
            official_versions(&[], &instances),
            vec!["1.21.1".to_string(), "1.20.1".to_string()]
        );
    }

    #[test]
    fn instance_names_yield_their_game_version() {
        let instances = vec![
            "1.21.1".to_string(),
            "1.21.1-Fabric".to_string(),
            "1.20.1-Forge".to_string(),
            "随便起的名字".to_string(),
        ];
        let choices = game_version_choices(&instances);
        assert_eq!(choices, vec!["1.21.1".to_string(), "1.20.1".to_string()]);
    }

    #[test]
    fn newer_versions_sort_first() {
        let instances = vec![
            "1.9.4".to_string(),
            "1.21.1".to_string(),
            "1.20.1".to_string(),
        ];
        assert_eq!(
            game_version_choices(&instances),
            vec![
                "1.21.1".to_string(),
                "1.20.1".to_string(),
                "1.9.4".to_string()
            ]
        );
    }

    /// 版本排序按语义走：数字段按数值、同基础版本正式版在预发布前、
    /// rc > pre > beta > alpha > snapshot、同阶段序号大的在前。
    #[test]
    fn semantic_game_versions_sort_newest_first() {
        let sorted = |mut versions: Vec<&str>| -> Vec<String> {
            let mut versions: Vec<String> = versions.drain(..).map(str::to_string).collect();
            newest_first(&mut versions);
            versions
        };

        // 截图里的那种情况：rc 不能排到正式版前面，26.4.1-rc-1 仍在 26.4 之前
        assert_eq!(
            sorted(vec!["26.4.1-rc-1", "26.4.1", "26.4", "26.3"]),
            vec!["26.4.1", "26.4.1-rc-1", "26.4", "26.3"]
        );
        // 数字段按数值比：1.9.4 不能压过 1.20.1
        assert_eq!(
            sorted(vec!["1.9.4", "1.21.1", "1.21", "1.20.1", "26.4"]),
            vec!["26.4", "1.21.1", "1.21", "1.20.1", "1.9.4"]
        );
        // 同阶段序号按数值比：rc-10 > rc-2，rc-1 > rc（没写序号当 0）
        assert_eq!(
            sorted(vec![
                "26.4.1-rc",
                "26.4.1-rc-1",
                "26.4.1-rc-2",
                "26.4.1-rc-10",
                "26.4.1"
            ]),
            vec![
                "26.4.1",
                "26.4.1-rc-10",
                "26.4.1-rc-2",
                "26.4.1-rc-1",
                "26.4.1-rc"
            ]
        );
        // 正式 > rc > pre > beta > alpha > snapshot（同一基础版本）
        assert_eq!(
            sorted(vec![
                "26.4.1-snapshot-1",
                "26.4.1-alpha-1",
                "26.4.1-beta-1",
                "26.4.1-pre-1",
                "26.4.1-rc-1",
                "26.4.1"
            ]),
            vec![
                "26.4.1",
                "26.4.1-rc-1",
                "26.4.1-pre-1",
                "26.4.1-beta-1",
                "26.4.1-alpha-1",
                "26.4.1-snapshot-1"
            ]
        );
        // 不带连字符的写法一样认：1.20.5-pre1、1.21-rc1；pre2 > pre1
        assert_eq!(
            sorted(vec![
                "1.20.5-pre1",
                "1.21",
                "1.20.5",
                "1.20.5-pre2",
                "1.20.5-rc1",
                "1.21-rc1"
            ]),
            vec![
                "1.21",
                "1.21-rc1",
                "1.20.5",
                "1.20.5-rc1",
                "1.20.5-pre2",
                "1.20.5-pre1"
            ]
        );
        // 末尾的 0 不改变基础版本：1.21.0-rc1 仍是 1.21 的预发布，不能跑到前面
        assert_eq!(
            sorted(vec!["1.21.0-rc1", "1.21", "1.21.0"]),
            vec!["1.21", "1.21.0", "1.21.0-rc1"]
        );
        // 构建元数据不参与优先级
        assert_eq!(version_key("1.21.1+build.5"), version_key("1.21.1"));
    }

    /// 非数字/装饰性后缀与旧版本不 panic，顺序确定且不盖过正式版。
    #[test]
    fn old_snapshots_and_decorative_suffixes_sort_predictably() {
        let mut versions: Vec<String> = [
            "1.20.1-Fabric",
            "1.20.1",
            "1.20.1-forge",
            "1.20.1-dev",
            "1.20.1-experimental",
            "1.20.1-snapshot-2",
            "1.20.1-rc1",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        newest_first(&mut versions);
        // 正式版压过所有后缀；rc > snapshot-2 > experimental（快照档）> dev >
        // 未知后缀（按字典序 forge > Fabric）；实例名带的后缀不能抢到前面
        assert_eq!(
            versions,
            vec![
                "1.20.1",
                "1.20.1-rc1",
                "1.20.1-snapshot-2",
                "1.20.1-experimental",
                "1.20.1-dev",
                "1.20.1-forge",
                "1.20.1-Fabric",
            ]
        );

        // 远古/周快照统一排在现代数字版本之后；档内 b > a、25w > 12w、inf > rd
        let mut old: Vec<String> = [
            "b1.7.3",
            "a1.2.6",
            "inf-20100618",
            "rd-132211",
            "25w46a",
            "12w01a",
            "1.0",
            "26.4.1",
            "未知版本",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        newest_first(&mut old);
        assert_eq!(
            old,
            vec![
                "26.4.1",
                "1.0",
                "25w46a",
                "12w01a",
                "b1.7.3",
                "a1.2.6",
                "inf-20100618",
                "rd-132211",
                "未知版本",
            ]
        );
        // 同周后缀字母 b 比 a 新
        assert!(version_key("25w46b") > version_key("25w46a"));
    }

    /// 详情页版本分组按同一套排序：26.4.1 正式版组排在 26.4.1-rc-1 组前面；
    /// 组内仍保持 API 返回的顺序。
    #[test]
    fn version_groups_put_the_release_before_its_release_candidate() {
        let mut view = DetailView::new("p".to_string(), "Fabric API".to_string());
        // 当前实例的偏好与这些版本都不匹配：不置顶，所有版本都留在分组里
        view.game_hint = Some("1.21.1".to_string());
        view.loader_hint = Some(LoaderKind::Fabric);
        view.versions = Some(vec![
            // API 顺序故意把 rc 组放前面
            version("0.92.0+26.4.1-rc-1", &["fabric"], &["26.4.1-rc-1"]),
            version("0.91.0+26.4.1-rc-1", &["fabric"], &["26.4.1-rc-1"]),
            version("0.90.0+26.4.1", &["fabric"], &["26.4.1"]),
            version("0.89.0+26.4", &["fabric"], &["26.4"]),
            version("0.88.0+26.3", &["fabric"], &["26.3"]),
        ]);
        let (pinned, groups) = view.grouped_versions();
        assert!(pinned.is_none());
        let shape: Vec<(&str, usize)> = groups
            .iter()
            .map(|g| (g.game.as_str(), g.versions.len()))
            .collect();
        assert_eq!(
            shape,
            vec![
                ("26.4.1", 1),
                ("26.4.1-rc-1", 2),
                ("26.4", 1),
                ("26.3", 1),
            ]
        );
        // 组内保持 API 顺序，不因为排序被重排
        let rc_group = groups.iter().find(|g| g.game == "26.4.1-rc-1").unwrap();
        let rc_versions: Vec<&str> = rc_group
            .versions
            .iter()
            .map(|v| v.version_number.as_str())
            .collect();
        assert_eq!(
            rc_versions,
            vec!["0.92.0+26.4.1-rc-1", "0.91.0+26.4.1-rc-1"]
        );
    }

    #[test]
    fn target_falls_back_to_the_first_instance() {
        let mut state = State::default();
        let instances = vec!["a".to_string(), "b".to_string()];
        state.pick_target(&instances, None);
        assert_eq!(state.target.as_deref(), Some("a"));

        // 选过的实例还在，就不该被换掉
        state.target = Some("b".to_string());
        state.pick_target(&instances, None);
        assert_eq!(state.target.as_deref(), Some("b"));

        // 实例没了才回退
        state.pick_target(&[], None);
        assert_eq!(state.target, None);
    }

    /// 安装目标跟着主页走：主页换版本，这里跟着换。
    #[test]
    fn target_follows_the_version_chosen_at_home() {
        let mut state = State::default();
        let instances = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        state.pick_target(&instances, Some("c"));
        assert_eq!(state.target.as_deref(), Some("c"), "该落到主页选中的版本");

        // 主页换了版本，安装目标跟着换
        state.pick_target(&instances, Some("a"));
        assert_eq!(state.target.as_deref(), Some("a"), "主页换了就得跟着换");

        // 主页没换时，玩家在下拉里自己挑的要留着
        state.target = Some("b".to_string());
        state.pick_target(&instances, Some("a"));
        assert_eq!(state.target.as_deref(), Some("b"), "主页没动就别顶掉手选");

        // 主页选中的那个没装成实例（或者已经被删）就退回第一个
        let mut fresh = State::default();
        fresh.pick_target(&instances, Some("missing"));
        assert_eq!(fresh.target.as_deref(), Some("a"));

        // 压根没有已装实例时保持空
        let mut empty = State::default();
        empty.pick_target(&[], Some("c"));
        assert_eq!(empty.target, None);
    }

    /// 从管理页点「下载模组」进来：目标钉在这一份实例上，不跟主页走。
    #[test]
    fn coming_from_the_manage_page_pins_the_instance_it_came_from() {
        let mut state = State::default();
        let instances = vec!["1.20.1".to_string(), "26.3-Fabric".to_string()];
        state.aim_at_instance("26.3-Fabric", "26.3", Some(LoaderKind::Fabric));

        // 三个筛选条件一次到位：装到哪儿、游戏版本、加载器。
        assert_eq!(state.target.as_deref(), Some("26.3-Fabric"));
        assert_eq!(state.game_version.as_deref(), Some("26.3"));
        assert_eq!(state.loader, Some(LoaderKind::Fabric));
        assert!(state.open, "跳过来就等于进过这一页了");
        // 来路也记下了：侧栏那行返回键要回这一份实例的管理页。
        assert_eq!(state.came_from.as_deref(), Some("26.3-Fabric"));

        // 主页选的是另一份，也不能把它顶掉 —— 否则装错地方。
        state.pick_target(&instances, Some("1.20.1"));
        assert_eq!(state.target.as_deref(), Some("26.3-Fabric"));

        // 玩家自己在下拉里挑了别的，钉子就该解开，之后跟着手选走。
        state.pinned_target = None;
        state.target = Some("1.20.1".to_string());
        state.pick_target(&instances, Some("1.20.1"));
        assert_eq!(state.target.as_deref(), Some("1.20.1"));
    }

    /// 侧栏那行返回键：从管理页跳过来的要回那一份实例的管理页，
    /// 从侧栏正常进来的仍然回首页。
    #[test]
    fn the_way_back_follows_where_the_player_came_from() {
        let mut state = State::default();
        assert!(state.back_hint().is_none(), "正常进来没有来路，不该多一行");

        state.aim_at_instance("26.3-Fabric", "26.3", Some(LoaderKind::Fabric));
        assert_eq!(state.back_hint().as_deref(), Some("管理页"));

        // 来路只在跳过来的这一趟作数：从侧栏正常进来时它是空的。
        state.came_from = None;
        assert!(state.back_hint().is_none());
    }

    /// 钉住的那一份实例被删掉了：钉子作废，退回跟主页走。
    #[test]
    fn a_pinned_instance_that_was_deleted_lets_the_home_version_back_in() {
        let mut state = State::default();
        state.aim_at_instance("26.3-Fabric", "26.3", Some(LoaderKind::Fabric));
        let left = vec!["1.20.1".to_string()];
        state.pick_target(&left, Some("1.20.1"));
        assert_eq!(state.target.as_deref(), Some("1.20.1"));
        assert!(state.pinned_target.is_none(), "钉子该跟着作废");
    }

    /// 清空筛选只退回「读哪些」，不动「怎么读」：排序得留着。
    #[test]
    fn clearing_filters_leaves_the_sort_alone() {
        let mut state = State {
            query: "create".to_string(),
            category: 3,
            game_version: Some("1.20.1".to_string()),
            loader: Some(LoaderKind::Fabric),
            sort: Sort::Downloads,
            version_typing: true,
            ..State::default()
        };
        assert!(state.has_filters());

        state.clear_filters();
        assert!(!state.has_filters(), "清完之后该一条都不剩");
        assert_eq!(state.query, "");
        assert_eq!(state.category, 0);
        assert_eq!(state.game_version, None);
        assert_eq!(state.loader, None);
        assert!(!state.version_typing, "版本输入框得跟着关上");
        assert_eq!(state.sort, Sort::Downloads, "排序是读法，不是筛选");
    }

    /// 一条可清的条件都没有时，键该是灰的 —— 按下去不该白搜一次。
    #[test]
    fn a_page_without_filters_has_nothing_to_clear() {
        let mut state = State::default();
        assert!(!state.has_filters());

        // 排序换了不算筛选条件
        state.sort = Sort::Newest;
        assert!(!state.has_filters());

        // 只有空白的关键词也不算
        state.query = "   ".to_string();
        assert!(!state.has_filters());

        state.query = "sodium".to_string();
        assert!(state.has_filters());
    }

    /// 认不出游戏版本时留空让玩家自己挑，别筛一个假版本号。
    #[test]
    fn an_unknown_game_version_leaves_the_filter_open() {
        let mut state = State::default();
        state.aim_at_instance("26.3-Fabric", "  ", None);
        assert_eq!(state.game_version, None);
        assert_eq!(state.loader, None);
        assert_eq!(state.kind, ProjectKind::Mod);
    }

    fn version(number: &str, loaders: &[&str], gv: &[&str]) -> ModVersion {
        ModVersion {
            id: format!("id-{}", number),
            name: String::new(),
            version_number: number.to_string(),
            game_versions: gv.iter().map(|v| v.to_string()).collect(),
            loaders: loaders.iter().map(|l| l.to_string()).collect(),
            downloads: 0,
            date: String::new(),
            file: None,
            dependencies: Vec::new(),
        }
    }

    #[test]
    fn markdown_badges_become_plain_text() {
        // Sodium 简介的真实样子：图片套链接、再来一段普通链接
        let text = concat!(
            "**Note** this is [great](https://example.com).

",
            "[![Buy me a coffee](https://cdn.modrinth.com/a.png)](https://ko-fi.com/x)
",
            "`code` and # heading



end",
        );
        let out = plain_markdown(text);
        assert_eq!(
            out,
            "Note this is great.

code and heading

end",
            "实际得到: {out:?}"
        );
    }

    #[test]
    fn raw_html_is_dropped() {
        let text = "<center>
<img src=\"https://cdn.modrinth.com/a.png\" width=\"1\">
</center>
谢谢";
        assert_eq!(plain_markdown(text), "谢谢");
        // 落单的 `<` 不能把后面的正文一起吞掉
        assert_eq!(plain_markdown("1 < 2 是对的"), "1  2 是对的");
    }

    #[test]
    fn markdown_without_markup_is_untouched() {
        assert_eq!(
            plain_markdown(
                "  hello
world  "
            ),
            "hello
world"
        );
        assert_eq!(plain_markdown(""), "");
        // 落单的方括号原样留着，不要吞掉用户看得见的字
        assert_eq!(plain_markdown("a [b"), "a [b");
    }

    #[test]
    fn detail_filters_are_applied_locally() {
        let mut view = DetailView::new("p".to_string(), "Sodium".to_string());
        view.versions = Some(vec![
            version("1.0", &["fabric"], &["1.21.1"]),
            version("0.9", &["forge"], &["1.20.1"]),
            version("0.8", &["fabric", "forge"], &["1.21.1", "1.20.1"]),
        ]);
        assert_eq!(view.visible_versions().len(), 3);

        view.loader = Some(LoaderKind::Fabric);
        assert_eq!(view.visible_versions().len(), 2);

        view.game_version = Some("1.21.1".to_string());
        assert_eq!(view.visible_versions().len(), 2);

        view.loader = Some(LoaderKind::NeoForge);
        assert!(view.visible_versions().is_empty());

        // 版本列表还没回来时不该报错，也不该显示「没有版本」
        let empty = DetailView::new("p".to_string(), "x".to_string());
        assert!(empty.visible_versions().is_empty());
    }

    #[test]
    fn each_kind_links_to_its_own_modrinth_section() {
        assert_eq!(project_page_url(ProjectKind::Mod, "sodium"), "https://modrinth.com/mod/sodium");
        assert_eq!(project_page_url(ProjectKind::ResourcePack, "x"), "https://modrinth.com/resourcepack/x");
        assert_eq!(project_page_url(ProjectKind::Shader, "y"), "https://modrinth.com/shader/y");
    }

    /// 源码与问题反馈是模组作者填的，画成按钮之前必须先过协议白名单。
    #[test]
    fn a_link_that_is_not_a_web_page_is_not_drawn() {
        let links = vec![
            ("Modrinth 页面", "https://modrinth.com/mod/sodium".to_string()),
            ("源码", "file:///C:/Windows/System32/cmd.exe".to_string()),
            ("问题反馈", "\\\\evil\\share\\x.exe".to_string()),
            ("别的", "https://github.com/a/b".to_string()),
        ];
        let kept = openable_links(links);
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].1, "https://modrinth.com/mod/sodium");
        assert_eq!(kept[1].1, "https://github.com/a/b");
    }

    #[test]
    fn a_wiki_entry_becomes_a_class_page() {
        assert_eq!(mcmod_page_url("2021"), "https://www.mcmod.cn/class/2021.html");
    }

    #[test]
    fn the_pinned_one_matches_the_instance_game_and_loader() {
        let mut view = DetailView::new("p".to_string(), "Sodium".to_string());
        view.versions = Some(vec![
            version("4.0", &["fabric"], &["1.21.4"]),
            version("3.9", &["fabric"], &["1.21.1"]),
            version("3.8", &["forge"], &["1.21.1"]),
            version("3.7", &["fabric"], &["1.21.1"]),
        ]);
        view.game_hint = Some("1.21.1".to_string());
        view.loader_hint = Some(LoaderKind::Fabric);

        // 置顶的不是「整表最新」（4.0 是别的游戏版本），而是
        // 「这个游戏版本 + 这个加载器」里最新的那一版
        assert_eq!(
            view.pinned_version().map(|v| v.version_number.as_str()),
            Some("3.9")
        );

        // 原版实例没有加载器偏好：这个游戏版本下最新的一版就行，
        // 不管它是给哪个加载器做的
        view.loader_hint = None;
        assert_eq!(
            view.pinned_version().map(|v| v.version_number.as_str()),
            Some("3.9")
        );

        // Forge 实例就得置顶 Forge 版
        view.loader_hint = Some(LoaderKind::Forge);
        assert_eq!(
            view.pinned_version().map(|v| v.version_number.as_str()),
            Some("3.8")
        );

        view.game_hint = Some("1.21.1".to_string());
        view.loader_hint = Some(LoaderKind::Fabric);
        // 手选的筛选比实例的提示优先
        view.loader = Some(LoaderKind::Fabric);
        assert_eq!(
            view.pinned_version().map(|v| v.version_number.as_str()),
            Some("3.9")
        );

        // 置顶那一版不会再出现在分组里
        let (pinned, groups) = view.grouped_versions();
        assert_eq!(pinned.map(|v| v.version_number.as_str()), Some("3.9"));
        assert!(!groups
            .iter()
            .any(|g| g.versions.iter().any(|v| v.version_number == "3.9")));
    }

    #[test]
    fn nothing_is_pinned_when_no_visible_version_fits() {
        let mut view = DetailView::new("p".to_string(), "Sodium".to_string());
        view.versions = Some(vec![
            version("4.0", &["fabric"], &["1.21.4"]),
            version("3.9", &["fabric"], &["1.21.1"]),
        ]);
        // 筛到 1.20.1：两个版本都不适配，一个都不该置顶
        view.game_version = Some("1.20.1".to_string());
        assert!(view.pinned_version().is_none());
        let (pinned, groups) = view.grouped_versions();
        assert!(pinned.is_none());
        assert!(groups.is_empty());
    }

    #[test]
    fn the_latest_one_is_pinned_and_the_rest_group_by_game() {
        let mut view = DetailView::new("p".to_string(), "Sodium".to_string());
        view.versions = Some(vec![
            version("3.0", &["fabric"], &["1.21.4"]),
            version("2.9", &["fabric"], &["1.21.1"]),
            version("2.8", &["fabric"], &["1.21.4"]),
            version("2.7", &["fabric"], &["1.20.1"]),
        ]);

        let (pinned, groups) = view.grouped_versions();
        // 只有一个置顶：最新那一版，且不再出现在分组里
        assert_eq!(pinned.map(|v| v.version_number.as_str()), Some("3.0"));
        let shape: Vec<(&str, usize)> = groups
            .iter()
            .map(|g| (g.game.as_str(), g.versions.len()))
            .collect();
        assert_eq!(shape, vec![("1.21.4", 1), ("1.21.1", 1), ("1.20.1", 1)]);
        // 组内保持 API 的时间倒序
        assert_eq!(groups[0].versions[0].version_number, "2.8");

        // 默认只展开当前实例那个游戏版本
        view.game_hint = Some("1.21.1".to_string());
        assert!(view.group_open("1.21.1"));
        assert!(!view.group_open("1.21.4"));
        // 手动收起的会被记住
        view.toggled.insert("1.21.1".to_string(), false);
        assert!(!view.group_open("1.21.1"));
    }

    #[test]
    fn opening_one_group_folds_the_others() {
        let mut view = DetailView::new("p".to_string(), "Sodium".to_string());
        view.game_hint = Some("1.21.1".to_string());
        let all: Vec<String> = ["1.21.4", "1.21.1", "1.20.1"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        // 默认：实例那个版本是开的
        assert!(view.group_open("1.21.1"));

        // 推开另一组，原来那组自己合上
        view.set_group_open("1.21.4", true, &all);
        assert!(view.group_open("1.21.4"));
        assert!(!view.group_open("1.21.1"));
        assert!(!view.group_open("1.20.1"));

        // 再推开第三组，前一组同样合上——永远只有一组开着
        view.set_group_open("1.20.1", true, &all);
        assert!(view.group_open("1.20.1"));
        assert!(!view.group_open("1.21.4"));
        assert!(!view.group_open("1.21.1"));

        // 收起自己不会顺手推开别人
        view.set_group_open("1.20.1", false, &all);
        assert!(!view.group_open("1.20.1"));
        assert!(!view.group_open("1.21.4"));
    }

    #[test]
    fn the_accordion_leaves_groups_off_this_page_alone() {
        let mut view = DetailView::new("p".to_string(), "Sodium".to_string());
        // 玩家之前在 1.19.2 那组上手动开过，随后把筛选收窄到只剩两组
        view.toggled.insert("1.19.2".to_string(), true);
        let shown: Vec<String> = ["1.21.4", "1.21.1"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        view.set_group_open("1.21.4", true, &shown);
        // 这一页上只剩 1.21.4 开着，1.19.2 的记忆不因为这次点击被抹掉
        assert!(view.group_open("1.21.4"));
        assert!(!view.group_open("1.21.1"));
        assert!(view.group_open("1.19.2"));
    }

    #[test]
    fn the_accordion_is_the_same_for_every_kind() {
        // 版本分组只在 `detail_page` 里画一次，所有类别共用同一份代码：
        // 光影包、资源包、数据包、整合包看到的都得是同一套「开一组、别的合上」。
        for kind in ProjectKind::ALL {
            let mut view = DetailView::new("p".to_string(), kind.label().to_string());
            view.game_hint = Some("1.21.1".to_string());
            let all: Vec<String> = ["1.21.4", "1.21.1", "1.20.1"]
                .iter()
                .map(|s| s.to_string())
                .collect();
            assert!(view.group_open("1.21.1"), "{:?} 默认开实例那一组", kind);
            view.set_group_open("1.20.1", true, &all);
            assert!(view.group_open("1.20.1"), "{:?}", kind);
            assert!(!view.group_open("1.21.1"), "{:?} 之前那组该合上", kind);
            assert!(!view.group_open("1.21.4"), "{:?}", kind);
        }
    }

    #[test]
    fn a_retry_says_which_mod_it_is_going_back_to() {
        let action = Action::RetryDetail(
            "AANobbMI".to_string(),
            "Sodium".to_string(),
            Some(("P7dR8mSH".to_string(), "Iris".to_string())),
        );
        // 操作日志里得能认出是哪一次重试，否则连点几下刷新只会看到几行一样的话
        assert_eq!(action.describe(), "资源下载：重新打开「Sodium」的详情");
    }

    #[test]
    fn a_filtered_out_version_is_never_pinned() {
        let mut view = DetailView::new("p".to_string(), "Sodium".to_string());
        view.versions = Some(vec![
            version("3.0", &["fabric"], &["1.21.4"]),
            version("2.9", &["fabric"], &["1.21.1"]),
        ]);
        // 筛到 1.21.1：置顶的必须是筛完还在的那个，3.0 不许越界冒出来
        view.game_version = Some("1.21.1".to_string());
        let (pinned, groups) = view.grouped_versions();
        assert_eq!(pinned.map(|v| v.version_number.as_str()), Some("2.9"));
        assert!(groups.is_empty());
    }

    #[test]
    fn switching_kind_clears_the_previous_ones_state() {
        let mut state = State {
            kind: ProjectKind::Mod,
            ..State::default()
        };
        state.category = 5;
        state.loader = Some(LoaderKind::Fabric);
        state.hits = vec![ModHit::default()];
        state.total = 12;
        state.offset = 40;
        state.error = Some("boom".to_string());

        state.switch_kind(ProjectKind::Shader);
        assert_eq!(state.kind, ProjectKind::Shader);
        // 分类下标得回 0：模组表有 15 项，光影表也有自己的第 5 项，
        // 留着旧下标会指到一个完全无关的分类
        assert_eq!(state.category, 0);
        assert!(state.hits.is_empty());
        assert_eq!(state.total, 0);
        assert_eq!(state.offset, 0);
        assert_eq!(state.error, None);
        // 加载器只对模组有意义
        assert_eq!(state.loader, None);
    }

    #[test]
    fn switching_back_to_mods_keeps_the_tab_usable() {
        let mut state = State {
            loader: Some(LoaderKind::Forge),
            ..State::default()
        };
        state.switch_kind(ProjectKind::ResourcePack);
        assert_eq!(state.loader, None, "切走后加载器要清掉");
        state.switch_kind(ProjectKind::Mod);
        assert_eq!(state.kind, ProjectKind::Mod);
        // 换回模组不会自动恢复上次的加载器——那是一次性的筛选，不是记忆
        assert_eq!(state.loader, None);
    }

    #[test]
    fn the_world_falls_back_but_keeps_a_manual_pick() {
        let mut state = State::default();
        assert_eq!(state.world, None, "还没挑过就是空的");

        state.pick_world(&["world".to_string(), "second".to_string()]);
        assert_eq!(state.world.as_deref(), Some("world"), "默认挑第一个");

        state.world = Some("second".to_string());
        state.pick_world(&["world".to_string(), "second".to_string()]);
        assert_eq!(state.world.as_deref(), Some("second"), "手挑的要留着");

        state.pick_world(&["fresh".to_string()]);
        assert_eq!(state.world.as_deref(), Some("fresh"), "存档没了就退回第一个");

        state.pick_world(&[]);
        assert_eq!(state.world, None, "一个存档都没有时清空");
    }

    #[test]
    fn datapacks_need_a_world_before_they_can_be_installed() {
        for kind in ProjectKind::ALL {
            let state = State {
                kind,
                ..State::default()
            };
            // 只有数据包要求先挑存档
            assert_eq!(
                kind.installs_into_world(),
                kind == ProjectKind::Datapack,
                "{:?}",
                kind
            );
            assert_eq!(state.world, None, "{:?} 一开始都没有存档", kind);
        }
    }

    #[test]
    fn each_kind_queries_its_own_project_type() {
        for kind in ProjectKind::ALL {
            let state = State {
                kind,
                ..State::default()
            };
            let spec = state.query_spec();
            assert_eq!(spec.kind, kind);
            assert_eq!(
                spec.category.as_deref(),
                Some(""),
                "{:?} 默认应该是全部分类",
                kind
            );
        }
    }

    #[test]
    fn the_filter_line_only_mentions_the_loader_for_mods() {
        let mut state = State {
            kind: ProjectKind::Mod,
            ..State::default()
        };
        assert!(state.filter_text().contains("加载器"));
        state.kind = ProjectKind::Shader;
        assert!(
            !state.filter_text().contains("加载器"),
            "光影包没有加载器这一维: {}",
            state.filter_text()
        );
        // 但得说清楚现在是哪一类
        assert!(state.filter_text().contains("光影包下载"));
    }

    #[test]
    fn an_empty_result_is_not_refetched_forever() {
        // 搜过了但一条没命中：`hits` 也是空的，不能因此每帧重搜
        let mut state = State {
            open: true,
            ..State::default()
        };
        state.searched = Some(ProjectKind::Mod);
        assert!(!state.needs_fetch(), "搜空之后不该再自动搜");
        // 换一类，就得重新搜
        state.switch_kind(ProjectKind::Shader);
        assert!(state.needs_fetch());
    }

    /// 每页条数只在候选表里取值；表外的（旧状态、手改的配置）退回默认。
    #[test]
    fn the_page_size_stays_on_the_menu() {
        let mut state = State::default();
        assert_eq!(state.page_size, 20);
        for size in [5, 10, 15, 20, 50, 100] {
            state.page_size = size;
            assert_eq!(state.page_limit(), size, "{} 该原样用", size);
            assert_eq!(state.query_spec().limit, size);
        }
        state.page_size = 7;
        assert_eq!(state.page_limit(), 20, "表外的条数退回默认");
        state.page_size = 0;
        assert_eq!(state.page_limit(), 20);
    }

    #[test]
    fn the_modpack_tab_does_not_ask_which_instance_to_install_into() {
        let mut state = State {
            kind: ProjectKind::Modpack,
            ..State::default()
        };
        // 整合包自己长成一个实例，这一维对它没有意义
        assert!(!state.kind.installs_into_instance());
        assert!(!state.filter_text().contains("加载器"));
        assert!(state.filter_text().contains("整合包下载"));
        // 从模组切到整合包时，上一类的加载器条件要清掉，别带过去
        state.kind = ProjectKind::Mod;
        state.loader = Some(LoaderKind::Fabric);
        state.switch_kind(ProjectKind::Modpack);
        assert_eq!(state.loader, None);
    }

    #[test]
    fn a_modpack_version_is_a_download_not_an_install() {
        // 三类东西里只有整合包走「下载 → 导入」这条路
        assert!(ProjectKind::Mod.installs_into_instance());
        assert!(ProjectKind::ResourcePack.installs_into_instance());
        assert!(ProjectKind::Shader.installs_into_instance());
        assert!(!ProjectKind::Modpack.installs_into_instance());
    }

    #[test]
    fn queries_start_on_the_first_page() {
        let state = State::default();
        let spec = state.query_spec();
        assert_eq!(spec.offset, 0);
        assert_eq!(spec.limit, DEFAULT_PAGE, "默认每页 20 条");
        assert_eq!(spec.category.as_deref(), Some(""));
        assert_eq!(spec.loader, None);
        assert_eq!(spec.game_version, None);
    }

    /// 搜索框的提示语只在**真的**能搜中文那一页许下那句承诺。
    ///
    /// 模组的查询词会先过 `modzh::translate` 换成英文名；其余四类原样发出去，
    /// 在模组页说「支持中英文搜索」的同时在资源包页也说一遍就是骗人了。
    #[test]
    fn only_the_mod_tab_promises_chinese_search() {
        assert_eq!(search_hint(ProjectKind::Mod), "支持中英文搜索");
        for kind in ProjectKind::ALL {
            if kind == ProjectKind::Mod {
                continue;
            }
            assert_eq!(search_hint(kind), format!("搜索{}…", kind.unit()), "{:?}", kind);
            assert!(
                !search_hint(kind).contains("中英"),
                "{:?} 这一页搜不了中文",
                kind
            );
        }
    }

    fn dependency(project: &str, kind: DependencyKind) -> aicraft_core::modrinth::Dependency {
        aicraft_core::modrinth::Dependency {
            project_id: Some(project.to_string()),
            version_id: None,
            file_name: None,
            kind,
        }
    }

    fn hit(id: &str, title: &str, slug: &str) -> ModHit {
        ModHit {
            id: id.to_string(),
            slug: slug.to_string(),
            title: title.to_string(),
            description: String::new(),
            author: String::new(),
            downloads: 0,
            follows: 0,
            versions: Vec::new(),
            loaders: Vec::new(),
            icon_url: None,
        }
    }

    #[test]
    fn only_the_newest_version_decides_what_is_required() {
        // 最新那版只要一个，旧版那两个不该跟着冒出来
        let mut newest = version("2.0", &["fabric"], &["1.21.1"]);
        newest.dependencies = vec![dependency("sodium-id", DependencyKind::Required)];
        let mut older = version("1.0", &["fabric"], &["1.20.1"]);
        older.dependencies = vec![
            dependency("fabric-api-id", DependencyKind::Required),
            dependency("iris-id", DependencyKind::Required),
        ];
        let ids = required_ids(&[newest, older]);
        assert_eq!(ids, vec!["sodium-id".to_string()]);
    }

    #[test]
    fn optional_and_embedded_dependencies_are_not_announced() {
        // 可选前置装了更好、内嵌的已经在这个 jar 里，都不该在下载页喊「你还缺东西」
        let mut only = version("1.0", &["fabric"], &["1.21.1"]);
        only.dependencies = vec![
            dependency("maybe", DependencyKind::Optional),
            dependency("inside", DependencyKind::Embedded),
            dependency("clash", DependencyKind::Incompatible),
        ];
        assert!(required_ids(&[only]).is_empty());
    }

    #[test]
    fn a_repeated_dependency_is_listed_once() {
        let mut only = version("1.0", &["fabric"], &["1.21.1"]);
        only.dependencies = vec![
            dependency("sodium-id", DependencyKind::Required),
            dependency("sodium-id", DependencyKind::Required),
        ];
        assert_eq!(required_ids(&[only]).len(), 1);
    }

    #[test]
    fn a_required_mod_that_is_already_in_the_instance_is_marked() {
        let mut view = DetailView::new("iris".to_string(), "Iris".to_string());
        let mut only = version("1.0", &["fabric"], &["1.21.1"]);
        only.dependencies = vec![dependency("AANobbMI", DependencyKind::Required)];
        view.versions = Some(vec![only]);
        let installed = vec!["sodium-fabric-0.6.0.jar".to_string()];
        view.fill_required(vec![hit("AANobbMI", "Sodium", "sodium")], &installed);
        assert_eq!(view.required.len(), 1);
        assert_eq!(view.required[0].title.as_deref(), Some("Sodium"));
        // slug 与图标地址要一路带到界面上：中文名靠 slug 查，
        // 图标靠 icon_url 去下 —— 少一个，那行就只剩个 id 加一块灰底。
        assert_eq!(view.required[0].slug, "sodium");
        assert!(view.required[0].icon_url.is_none(), "测试里的 hit 没有图标");
        assert!(view.required[0].installed, "文件名对得上就算装了");
        // 换了安装目标：按新实例的 mods/ 重标，不必重取前置名单。
        view.refresh_required_installed(&[]);
        assert!(!view.required[0].installed, "新实例里没有它，标记该撤掉");
        view.refresh_required_installed(&["sodium.jar".to_string()]);
        assert!(view.required[0].installed, "新实例里文件名对得上就该亮");
        assert_eq!(view.required.len(), 1, "名单本身不该被改动");
    }

    #[test]
    fn a_required_mod_that_is_missing_offers_a_way_to_get_it() {
        let mut view = DetailView::new("iris".to_string(), "Iris".to_string());
        let mut only = version("1.0", &["fabric"], &["1.21.1"]);
        only.dependencies = vec![dependency("P7dR8mSH", DependencyKind::Required)];
        view.versions = Some(vec![only]);
        view.fill_required(vec![hit("P7dR8mSH", "Fabric API", "fabric-api")], &[]);
        assert!(!view.required[0].installed);
        // 名字没回来时也得有东西可显示、可点
        view.fill_required(Vec::new(), &[]);
        assert_eq!(view.required[0].title, None);
        assert_eq!(view.required[0].id, "P7dR8mSH");
        // 名字没回来时 slug 也是空的，界面上退回显示 id
        assert_eq!(view.required[0].slug, "");
    }

    #[test]
    fn the_long_description_starts_collapsed() {
        // 默认收起：Modrinth 的长描述动辄几十行，摊着会把版本列表顶出屏幕
        let view = DetailView::new("create".to_string(), "Create".to_string());
        assert!(!view.body_open);
        // 从「需要前置」跳进来也一样收起
        let view = DetailView::new_from(
            "create".to_string(),
            "Create".to_string(),
            ("sodium".to_string(), "Sodium".to_string()),
        );
        assert!(!view.body_open);
    }

    #[test]
    fn the_intro_height_changes_without_a_jump() {
        // 收起露一行、展开露全文：中间是连续的单调整数，没有哪一步突然多出
        // 或少掉一整行。
        let first = 15.0;
        let full = 120.0;
        let mut last = intro_visible_height(0.0, first, full);
        assert_eq!(last, first);
        let steps = 400;
        let max_step = (full - first) / steps as f32 + 0.01;
        for step in 1..=steps {
            let now = intro_visible_height(step as f32 / steps as f32, first, full);
            assert!(
                now >= last - 1e-4,
                "可见高度该只增不减：{last} -> {now}"
            );
            assert!(
                now - last <= max_step,
                "第 {step} 步高度跳了：{last} -> {now}"
            );
            last = now;
        }
        assert_eq!(intro_visible_height(1.0, first, full), full);
        // 越界进度夹在两头
        assert_eq!(intro_visible_height(-1.0, first, full), first);
        assert_eq!(intro_visible_height(2.0, first, full), full);
        // 限高后的 full 小于首行高时也不能倒着缩：至少先露第一行。
        assert_eq!(intro_visible_height(1.0, 30.0, 10.0), 30.0);
    }

    /// 真跑一帧帧的展开动画：卡片高度逐帧连续变化，收尾那一帧不会突然掉一行。
    #[test]
    fn the_detail_card_does_not_jump_while_the_intro_opens() {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        let detail = ModDetail {
            id: "test".to_string(),
            slug: "test".to_string(),
            title: "Test".to_string(),
            description: "desc".to_string(),
            body: "第一行介绍\n第二行介绍\n第三行介绍\n第四行介绍\n第五行介绍\n第六行介绍"
                .to_string(),
            ..Default::default()
        };
        let mut icons = icons::Cache::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::new(720.0, 600.0));
        let mut run = |time: f64, open: bool| -> f32 {
            let mut height = 0.0;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(time),
                    predicted_dt: 0.001,
                    ..Default::default()
                },
                |ui| {
                    ui.set_width(600.0);
                    detail_head(ui, &detail, &mut icons, ProjectKind::Mod, open, true);
                    height = ui.min_rect().height();
                },
            );
            out.textures_delta.clear();
            height
        };
        let collapsed = run(0.0, false);
        // 1ms 一帧推到 0.3s：展开动画 0.2s 走完，每一帧高度变化都很小。
        let mut last = collapsed;
        let mut prev = 0.0;
        let mut max_step = 0.0_f32;
        for frame in 1..=300 {
            let now_time = frame as f64 * 0.001;
            let now = run(now_time, true);
            let step = (now - last).abs();
            if step > max_step {
                max_step = step;
            }
            assert!(
                step < 8.0,
                "第 {frame} 帧（{prev:.3}s→{now_time:.3}s）卡片高度跳了 {step:.1}：{last} -> {now}"
            );
            last = now;
            prev = now_time;
        }
        assert!(
            last > collapsed + 30.0,
            "展开后卡片该明显变高：收起 {collapsed}，展开 {last}"
        );
    }

    /// 展开/收起全程逐帧取证：简介只有一份全文 galley，文字原点钉在槽顶，
    /// 变的只是裁剪框露出的高度；卡片高度平滑单调。
    #[test]
    fn the_intro_text_stays_pinned_while_it_opens_and_closes() {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        let body = (1..=12)
            .map(|i| format!("第{i}行介绍文字，讲的是这个模组做什么。"))
            .collect::<Vec<_>>()
            .join("\n");
        let detail = ModDetail {
            id: "intro-pinned".to_string(),
            slug: "intro-pinned".to_string(),
            title: "Intro".to_string(),
            description: "desc".to_string(),
            body: body.clone(),
            ..Default::default()
        };
        let mut icons = icons::Cache::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::new(720.0, 600.0));
        let mut run = |time: f64, open: bool| -> (Vec<PaintedText>, f32) {
            let mut card_h = 0.0;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(time),
                    predicted_dt: 0.001,
                    ..Default::default()
                },
                |ui| {
                    ui.set_width(600.0);
                    detail_head(ui, &detail, &mut icons, ProjectKind::Mod, open, true);
                    card_h = ui.min_rect().height();
                },
            );
            out.textures_delta.clear();
            let mut texts = Vec::new();
            for clipped in &out.shapes {
                raw_painted_texts(&clipped.shape, clipped.clip_rect, &mut texts);
            }
            (texts, card_h)
        };
        // 简介的每一帧都只该有一个文字 shape（全文那一份）；不能有预览/正文两份。
        let intro_shape = |texts: &[PaintedText]| -> PaintedText {
            let matches: Vec<&PaintedText> = texts
                .iter()
                .filter(|(text, ..)| text.contains("行介绍文字"))
                .collect();
            assert_eq!(
                matches.len(),
                1,
                "任一帧都只该画一份简介文字，实际 {} 份：{:?}",
                matches.len(),
                matches
                    .iter()
                    .map(|t| t.0.chars().take(18).collect::<String>())
                    .collect::<Vec<_>>()
            );
            (*matches[0]).clone()
        };
        let (collapsed_texts, collapsed_h) = run(0.0, false);
        let base = intro_shape(&collapsed_texts);
        let base_pos = base.1;
        let first_rect = visible_text_rect(&base);
        let first_h = first_rect.height();
        assert!(
            first_h > 5.0 && first_h < 30.0,
            "收起态该只露一行，实际高 {first_h}"
        );
        assert!((first_rect.top() - base_pos.y).abs() <= 0.01);

        let mut last_h = collapsed_h;
        let mut last_visible = first_h;
        let mut last_step = 0.0_f32;
        let mut max_step = 0.0_f32;
        let mut saw_mid = false;
        for frame in 1..=300 {
            let time = frame as f64 * 0.001;
            let (texts, h) = run(time, true);
            let shape = intro_shape(&texts);
            assert!(
                (shape.1.x - base_pos.x).abs() <= 0.01
                    && (shape.1.y - base_pos.y).abs() <= 0.01,
                "第 {frame} 帧展开时首行原点动了：{base_pos:?} -> {:?}",
                shape.1
            );
            assert!(
                (shape.3 - 1.0).abs() <= 0.01,
                "简介不该再淡入淡出：opacity {}",
                shape.3
            );
            let rect = visible_text_rect(&shape);
            let visible = rect.height();
            assert!(
                visible >= last_visible - 0.01,
                "第 {frame} 帧可见高度回缩：{last_visible} -> {visible}"
            );
            assert!(
                (rect.top() - base_pos.y).abs() <= 0.01,
                "可见区顶边该钉在首行原点：{:?}",
                rect
            );
            last_visible = visible;
            let step = h - last_h;
            assert!(
                step >= -0.01,
                "第 {frame} 帧卡片高度回缩：{last_h} -> {h}"
            );
            assert!(step < 8.0, "第 {frame} 帧卡片高度跳了 {step:.2}");
            max_step = max_step.max(step);
            last_step = step;
            last_h = h;
            if visible > first_h + 1.0 && visible < 149.0 {
                saw_mid = true;
            }
        }
        assert!(saw_mid, "展开途中该有介于一行与限高之间的中间帧");
        assert!(
            (last_visible - BODY_MAX_H).abs() <= 0.5,
            "长简介完全展开该限高 150，实际 {last_visible}"
        );
        assert!(
            last_h > collapsed_h + 80.0,
            "展开后卡片该明显变高：{collapsed_h} -> {last_h}"
        );
        assert!(
            max_step < 8.0 && last_step < 2.0,
            "末帧该平滑收尾：最大步进 {max_step}，末步进 {last_step}"
        );

        // 收起：文字原点仍不动、可见高度与卡片高度单调回落，最后回到收起态原高。
        let mut last_step = 0.0_f32;
        let mut collapse_mid = false;
        for frame in 1..=300 {
            let time = 0.300 + frame as f64 * 0.001;
            let (texts, h) = run(time, false);
            let shape = intro_shape(&texts);
            assert!(
                (shape.1.x - base_pos.x).abs() <= 0.01
                    && (shape.1.y - base_pos.y).abs() <= 0.01,
                "第 {frame} 帧收起时首行原点动了：{base_pos:?} -> {:?}",
                shape.1
            );
            let rect = visible_text_rect(&shape);
            let visible = rect.height();
            assert!(
                visible <= last_visible + 0.01,
                "第 {frame} 帧收起时可见高度回升：{last_visible} -> {visible}"
            );
            last_visible = visible;
            let step = last_h - h;
            assert!(
                step >= -0.01,
                "第 {frame} 帧收起时卡片高度回升：{last_h} -> {h}"
            );
            assert!(step < 8.0, "第 {frame} 帧收起时卡片高度跳了 {step:.2}");
            last_step = step;
            last_h = h;
            if visible > first_h + 1.0 && visible < 149.0 {
                collapse_mid = true;
            }
        }
        assert!(collapse_mid, "收起途中该有中间帧");
        assert!(
            (last_visible - first_h).abs() <= 0.01,
            "收起到头该只剩第一行：{first_h} -> {last_visible}"
        );
        assert!(
            (last_h - collapsed_h).abs() <= 0.5,
            "收起到头卡片该回到原高：{collapsed_h} -> {last_h}"
        );
        assert!(last_step < 2.0, "收起末帧该平滑收尾：{last_step}");
    }

    /// 长简介：完全展开后限高 150 且可在框内滚动；滚轮只滚简介不滚外层；
    /// 收起到头内部偏移立即归零，再展开从第一行开始；收起态内部不接滚轮。
    #[test]
    fn a_long_intro_scrolls_only_when_open_and_restarts_from_the_top() {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        let body = (1..=24)
            .map(|i| format!("第{i}行介绍文字，这一行用来把正文撑过一百五十像素。"))
            .collect::<Vec<_>>()
            .join("\n");
        let detail = ModDetail {
            id: "intro-scroll".to_string(),
            slug: "intro-scroll".to_string(),
            title: "Long Intro".to_string(),
            description: "desc".to_string(),
            body: body.clone(),
            ..Default::default()
        };
        let mut icons = icons::Cache::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::new(720.0, 600.0));
        let mut run = |time: f64,
                       open: bool,
                       events: Vec<egui::Event>|
         -> (Vec<PaintedText>, f32, f32) {
            let mut outer_id = egui::Id::NULL;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(time),
                    predicted_dt: 1.0 / 60.0,
                    events,
                    ..Default::default()
                },
                |ui| {
                    ui.set_width(600.0);
                    outer_id = ui.make_persistent_id(egui::IdSalt::new("res-detail"));
                    egui::ScrollArea::vertical()
                        .id_salt("res-detail")
                        .auto_shrink([false, false])
                        .max_height(400.0)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            detail_head(ui, &detail, &mut icons, ProjectKind::Mod, open, true);
                            // 撑高外层内容，保证外层页面本身也能滚。
                            ui.add_space(700.0);
                        });
                },
            );
            out.textures_delta.clear();
            let mut texts = Vec::new();
            for clipped in &out.shapes {
                raw_painted_texts(&clipped.shape, clipped.clip_rect, &mut texts);
            }
            let inner_id = ctx
                .data(|d| {
                    d.get_temp::<egui::Id>(egui::Id::NULL.with((
                        "res-detail-body-id",
                        "intro-scroll",
                    )))
                })
                .unwrap_or(egui::Id::NULL);
            let inner = ctx
                .data_mut(|d| d.get_persisted::<egui::scroll_area::State>(inner_id))
                .map(|s| s.clamped_offset().y)
                .unwrap_or(0.0);
            let outer = ctx
                .data_mut(|d| d.get_persisted::<egui::scroll_area::State>(outer_id))
                .map(|s| s.clamped_offset().y)
                .unwrap_or(0.0);
            (texts, inner, outer)
        };
        let body_shape = |texts: &[PaintedText]| -> PaintedText {
            let hits: Vec<&PaintedText> = texts.iter().filter(|t| t.0 == body).collect();
            assert_eq!(hits.len(), 1, "一帧该只画一份正文，实际 {}", hits.len());
            hits[0].clone()
        };
        let (texts, inner, outer) = run(0.0, false, vec![]);
        let base = body_shape(&texts);
        let base_pos = base.1;
        assert_eq!(inner, 0.0);
        assert_eq!(outer, 0.0);
        let first_h = visible_text_rect(&base).height();

        // 展开到完全打开；过渡途中内部偏移一直钉在 0，文字原点不动。
        let mut t = 0.0_f64;
        for frame in 1..=300 {
            t += 0.001;
            let (texts, inner, _) = run(t, true, vec![]);
            assert_eq!(
                inner, 0.0,
                "第 {frame} 帧：展开途中内部偏移该一直是 0（实际 {inner}）"
            );
            let shape = body_shape(&texts);
            assert!(
                (shape.1 - base_pos).length() <= 0.01,
                "第 {frame} 帧正文原点动了：{base_pos:?} -> {:?}",
                shape.1
            );
        }
        let (texts, inner, outer) = run(t + 0.001, true, vec![]);
        let shape = body_shape(&texts);
        let expanded_h = visible_text_rect(&shape).height();
        assert!(
            (expanded_h - BODY_MAX_H).abs() <= 0.5,
            "长简介完全展开该限高 150，实际 {expanded_h}"
        );
        assert_eq!(inner, 0.0);
        assert_eq!(outer, 0.0);

        // 完全展开后，鼠标在正文上滚轮：只滚简介，外层详情页不动。
        let pointer = egui::pos2(base_pos.x + 60.0, base_pos.y + 30.0);
        t += 0.02;
        // 先让指针停在正文上，再滚一格（egui 的悬停判定吃上一帧的指针位置）。
        // 滚一格不会撞到底，内层不该把滚轮链给外层页面。
        let _ = run(t, true, vec![egui::Event::PointerMoved(pointer)]);
        t += 0.016;
        let mut last = run(
            t,
            true,
            vec![egui::Event::PointerMoved(pointer), wheel_down()],
        );
        for _ in 0..90 {
            t += 0.016;
            last = run(t, true, vec![egui::Event::PointerMoved(pointer)]);
        }
        let (_texts, moved_inner, moved_outer) = last;
        assert!(
            moved_inner > 0.0,
            "完全展开后鼠标在正文上滚轮该能滚动简介，内部偏移 {moved_inner}（外层 {moved_outer}）"
        );
        assert!(
            moved_inner < BODY_MAX_H * 2.0,
            "一格滚轮不该把长简介滚到底：内部偏移 {moved_inner}"
        );
        assert_eq!(
            moved_outer, 0.0,
            "正文滚动不该带动外层详情页，外层偏移 {moved_outer}"
        );

        // 收起：从第一帧起内部偏移立即归零、文字原点不动，可见高度单调回落到第一行。
        // 时间只往前挪一帧：egui 在连续重绘时用真实时间差算动画，跳一大步会让收起瞬间走完。
        let t_close = t + 0.016;
        let mut last_visible = expanded_h;
        let mut collapse_mid = false;
        for frame in 1..=300 {
            let time = t_close + frame as f64 * 0.001;
            let (texts, inner, _) = run(time, false, vec![]);
            assert_eq!(
                inner, 0.0,
                "第 {frame} 帧收起时内部偏移该立即归零，实际 {inner}"
            );
            let shape = body_shape(&texts);
            assert!(
                (shape.1 - base_pos).length() <= 0.01,
                "第 {frame} 帧收起时正文原点动了：{base_pos:?} -> {:?}",
                shape.1
            );
            let visible = visible_text_rect(&shape).height();
            assert!(
                visible <= last_visible + 0.01,
                "第 {frame} 帧收起时可见高度回升：{last_visible} -> {visible}"
            );
            last_visible = visible;
            if visible > first_h + 1.0 && visible < BODY_MAX_H - 1.0 {
                collapse_mid = true;
            }
        }
        assert!(collapse_mid, "收起途中该有中间帧");
        assert!(
            (last_visible - first_h).abs() <= 0.01,
            "收起到头该只剩第一行：{first_h} -> {last_visible}"
        );

        // 再展开：内部偏移一直为 0，从第一行原位露出来。
        let t_open = t_close + 0.301;
        for frame in 1..=300 {
            let time = t_open + frame as f64 * 0.001;
            let (texts, inner, _) = run(time, true, vec![]);
            assert_eq!(
                inner, 0.0,
                "重开第 {frame} 帧内部偏移应保持 0，实际 {inner}"
            );
            let shape = body_shape(&texts);
            assert!(
                (shape.1 - base_pos).length() <= 0.01,
                "重开第 {frame} 帧正文该从首行原位开始：{base_pos:?} -> {:?}",
                shape.1
            );
        }
        let (texts, inner, outer) = run(t_open + 0.301, true, vec![]);
        assert_eq!(inner, 0.0, "重开到顶内部偏移该是 0");
        assert_eq!(outer, 0.0);
        assert!(
            (visible_text_rect(&body_shape(&texts)).height() - BODY_MAX_H).abs() <= 0.5,
            "重开完全展开该仍限高 150"
        );

        // 收起态（t=0）内部滚动区不接滚轮：滚轮交给外层页面，内部偏移保持 0。
        let t2 = t_open + 0.302;
        for frame in 1..=300 {
            let time = t2 + frame as f64 * 0.001;
            let (texts, inner, _) = run(time, false, vec![]);
            assert_eq!(inner, 0.0, "收起第 {frame} 帧内部偏移该为 0");
            let shape = body_shape(&texts);
            assert!((shape.1 - base_pos).length() <= 0.01);
        }
        let mut t_wheel = t2 + 0.301;
        let pointer = egui::pos2(base_pos.x + 60.0, base_pos.y + 5.0);
        let (_texts, mut inner, mut outer) = run(
            t_wheel,
            false,
            vec![egui::Event::PointerMoved(pointer), wheel_down()],
        );
        for _ in 0..90 {
            t_wheel += 0.016;
            let (_texts, inner_now, outer_now) =
                run(t_wheel, false, vec![egui::Event::PointerMoved(pointer)]);
            inner = inner_now;
            outer = outer_now;
        }
        assert_eq!(
            inner, 0.0,
            "未展开时内部滚动区不该可滚，实际偏移 {inner}"
        );
        assert!(
            outer > 0.0,
            "收起态的滚轮该交给外层页面，外层偏移 {outer}"
        );
    }

    /// 关掉界面动画时：展开/收起一帧直接到终态，没有中间帧。
    #[test]
    fn the_intro_skips_the_transition_when_animation_is_off() {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        let body = (1..=12)
            .map(|i| format!("第{i}行介绍文字，讲的是这个模组做什么。"))
            .collect::<Vec<_>>()
            .join("\n");
        let detail = ModDetail {
            id: "intro-no-anim".to_string(),
            slug: "intro-no-anim".to_string(),
            title: "Intro".to_string(),
            description: "desc".to_string(),
            body: body.clone(),
            ..Default::default()
        };
        let mut icons = icons::Cache::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::new(720.0, 600.0));
        let mut run = |time: f64, open: bool| -> (PaintedText, f32, f32) {
            let mut card_h = 0.0;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(time),
                    predicted_dt: 0.001,
                    ..Default::default()
                },
                |ui| {
                    ui.set_width(600.0);
                    detail_head(ui, &detail, &mut icons, ProjectKind::Mod, open, false);
                    card_h = ui.min_rect().height();
                },
            );
            out.textures_delta.clear();
            let mut texts = Vec::new();
            for clipped in &out.shapes {
                raw_painted_texts(&clipped.shape, clipped.clip_rect, &mut texts);
            }
            let hits: Vec<&PaintedText> = texts.iter().filter(|t| t.0 == body).collect();
            assert_eq!(hits.len(), 1, "一帧该只画一份正文");
            (hits[0].clone(), card_h, hits[0].3)
        };
        let (base, collapsed_h, _) = run(0.0, false);
        let base_pos = base.1;
        let first_h = visible_text_rect(&base).height();
        let (open, open_h, open_opacity) = run(0.016, true);
        assert!((open.1 - base_pos).length() <= 0.01, "开动画一帧到位时正文该钉在原位");
        assert!((open_opacity - 1.0).abs() <= 0.01);
        let open_visible = visible_text_rect(&open).height();
        assert!(
            (open_visible - BODY_MAX_H).abs() <= 0.5,
            "关动画展开一帧该直接到限高 150，实际 {open_visible}"
        );
        assert!(open_h > collapsed_h + 80.0, "关动画展开一帧该直接到终态高度");
        let (closed, closed_h, _) = run(0.032, false);
        assert!((closed.1 - base_pos).length() <= 0.01, "关动画收起一帧该回到原位");
        assert!(
            (visible_text_rect(&closed).height() - first_h).abs() <= 0.01,
            "关动画收起一帧该只剩第一行"
        );
        assert!(
            (closed_h - collapsed_h).abs() <= 0.5,
            "关动画收起一帧该回到原高：{collapsed_h} -> {closed_h}"
        );
    }

    #[test]
    fn a_one_line_intro_does_not_get_an_arrow() {
        // 一行放得下就没什么可展开的，箭头点下去只会让人以为坏了
        assert!(!body_needs_arrow("A small mod."));
        assert!(!body_needs_arrow("   "));
        assert!(!body_needs_arrow(""));
        // 两行就要收：不收起会把版本列表顶下去
        assert!(body_needs_arrow("first line\nsecond line"));
        // 一行但很长，也会被窗口宽度截掉，同样需要展开
        assert!(body_needs_arrow(&"很长的介绍".repeat(20)));
    }

    #[test]
    fn a_prefix_match_needs_a_separator() {
        // `sodium` 不该把 `sodium-extra` 认成同一个：那是另一个模组
        assert!(same_mod("sodium", "sodium-fabric-0.6.0.jar"));
        assert!(same_mod("Sodium", "[钠]sodium.jar"));
        assert!(!same_mod("sodium", "sodium-extra-1.0.jar"));
        assert!(same_mod("fabric_api", "fabric-api-0.92.jar"));
        assert!(!same_mod("", "anything.jar"));
    }

    /// 「返回顶部」只在列表离开顶端之后才亮；半像素以内的尾巴不算。
    #[test]
    fn the_back_to_top_button_is_ready_only_after_scrolling_down() {
        assert!(!back_to_top_ready(0.0));
        assert!(!back_to_top_ready(0.4), "像素取整留下的尾巴不该点亮按钮");
        assert!(!back_to_top_ready(-12.0), "顶端回弹的负偏移不算离开顶端");
        assert!(back_to_top_ready(1.0));
        assert!(back_to_top_ready(480.0));
    }

    /// 回顶曲线：三次缓出，从起点单调降到 0，前半段走完一半以上距离。
    #[test]
    fn the_scroll_top_curve_eases_out_and_lands_exactly_on_top() {
        let from = 400.0_f32;
        let duration = 0.3_f32;
        assert_eq!(scroll_top_offset(from, duration, 0.0), from, "t=0 该还在起点");
        assert_eq!(scroll_top_offset(from, duration, duration), 0.0, "t=1 该正好到顶");
        assert_eq!(
            scroll_top_offset(from, duration, duration + 1.0),
            0.0,
            "走满后不该越过 0"
        );
        // 三次缓出：t=0.5 时已经走完 1-(1-0.5)^3 = 87.5% 的距离。
        let mid = scroll_top_offset(from, duration, duration * 0.5);
        assert!(
            mid < from * 0.5,
            "缓出该在前半段走过一半以上距离，实际中点还剩 {mid}"
        );
        assert!(
            (mid - from * 0.125).abs() < 0.01,
            "中点该只剩八分之一，实际 {mid}"
        );
        // 每一步都不许往回走，最后一步精确落在 0。
        let mut last = from;
        for step in 1..=40 {
            let now = scroll_top_offset(from, duration, duration * step as f32 / 40.0);
            assert!(now <= last + 1e-4, "偏移该单调下降：{last} -> {now}");
            last = now;
        }
        assert_eq!(last, 0.0);
        // 起点已在顶端或时长非正：直接给 0，不做无意义的动画。
        assert_eq!(scroll_top_offset(0.0, duration, 0.0), 0.0);
        assert_eq!(scroll_top_offset(-8.0, duration, 0.0), 0.0);
        assert_eq!(scroll_top_offset(from, 0.0, 0.0), 0.0);
        // 时长按距离自适应，夹在 0.22–0.38 秒，最长不超过 0.45 秒。
        assert!((scroll_top_duration(0.0) - SCROLL_TOP_MIN_SECS).abs() < 1e-6);
        assert!(
            (scroll_top_duration(SCROLL_TOP_FULL_DISTANCE) - SCROLL_TOP_MAX_SECS).abs() < 1e-6
        );
        assert!((scroll_top_duration(99999.0) - SCROLL_TOP_MAX_SECS).abs() < 1e-6);
        assert!(
            scroll_top_duration(200.0) > scroll_top_duration(50.0),
            "越远该走越久"
        );
        assert!(
            scroll_top_duration(99999.0) <= 0.45,
            "最远的距离耗时就该不超过 0.45 秒"
        );
    }

    /// 把一帧里画出来的文字连同它被裁剪后的矩形收出来，供无头渲染测试按内容找控件。
    fn painted_texts(
        shape: &egui::epaint::Shape,
        clip: egui::Rect,
        out: &mut Vec<(String, egui::Rect)>,
    ) {
        match shape {
            egui::epaint::Shape::Text(text) => {
                let rect = egui::Rect::from_min_size(text.pos, text.galley.size()).intersect(clip);
                out.push((text.galley.text().to_string(), rect));
            }
            egui::epaint::Shape::Vec(items) => {
                for item in items {
                    painted_texts(item, clip, out);
                }
            }
            _ => {}
        }
    }

    /// 一帧里画出来的一条文字：全文、原点、排版尺寸、不透明度系数、裁剪矩形。
    type PaintedText = (String, egui::Pos2, egui::Vec2, f32, egui::Rect);

    /// 把一帧里画出来的文字连同原点与裁剪框收出来（简介逐帧取证用）。
    fn raw_painted_texts(
        shape: &egui::epaint::Shape,
        clip: egui::Rect,
        out: &mut Vec<PaintedText>,
    ) {
        match shape {
            egui::epaint::Shape::Text(text) => out.push((
                text.galley.text().to_string(),
                text.pos,
                text.galley.size(),
                text.opacity_factor,
                clip,
            )),
            egui::epaint::Shape::Vec(items) => {
                for item in items {
                    raw_painted_texts(item, clip, out);
                }
            }
            _ => {}
        }
    }

    /// 一条文字实际露出来的矩形：排版矩形 ∩ 裁剪框。
    fn visible_text_rect(text: &PaintedText) -> egui::Rect {
        egui::Rect::from_min_size(text.1, text.2).intersect(text.4)
    }

    /// 无头跑「资源下载」结果页的一帧：返回（动作、按钮矩形、列表真实落盘的偏移）。
    #[allow(clippy::too_many_arguments)]
    fn render_resources(
        ctx: &egui::Context,
        screen: egui::Rect,
        state: &mut State,
        instances: &[String],
        releases: &[crate::versions::Entry],
        animate: bool,
        time: f64,
        events: Vec<egui::Event>,
    ) -> (Option<Action>, Option<egui::Rect>, f32) {
        let mut action = None;
        let mut list_id = egui::Id::NULL;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                predicted_dt: 1.0 / 60.0,
                events,
                ..Default::default()
            },
            |ui| {
                list_id = ui.make_persistent_id(egui::IdSalt::new("resources-list"));
                action = page(
                    ui,
                    state,
                    Targets {
                        instances,
                        worlds: &[],
                        releases,
                    },
                    None,
                    None,
                    animate,
                    None,
                );
            },
        );
        out.textures_delta.clear();
        let mut texts = Vec::new();
        for clipped in &out.shapes {
            painted_texts(&clipped.shape, clipped.clip_rect, &mut texts);
        }
        let button = texts
            .iter()
            .find(|(text, _)| text == "返回顶部")
            .map(|(_, rect)| *rect);
        let offset = ctx
            .data_mut(|d| d.get_persisted::<egui::scroll_area::State>(list_id))
            .map(|s| s.clamped_offset().y)
            .unwrap_or(0.0);
        (action, button, offset)
    }

    /// 结果列表的测试状态：20 条模组、停在第 2 页，故意让页码与顶端不同。
    fn resources_fixture() -> State {
        State {
            open: true,
            searched: Some(ProjectKind::Mod),
            kind: ProjectKind::Mod,
            offset: 20,
            total: 100,
            hits: (0..20)
                .map(|i| hit(&format!("mod-{i}"), &format!("模组 {i}"), "mod"))
                .collect(),
            ..State::default()
        }
    }

    fn wheel_down() -> egui::Event {
        egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -120.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: egui::Modifiers::NONE,
        }
    }

    fn primary_click(pressed: bool, pos: egui::Pos2) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    /// 把指针停在列表上滚下去一段，再空跑几帧让平滑滚动落定；返回（下一帧时刻、落定偏移）。
    fn scroll_resources_down(
        ctx: &egui::Context,
        screen: egui::Rect,
        state: &mut State,
        instances: &[String],
        releases: &[crate::versions::Entry],
        animate: bool,
        mut t: f64,
    ) -> (f64, f32) {
        let list_pos = egui::pos2(450.0, 260.0);
        for _ in 0..20 {
            let _ = render_resources(
                ctx,
                screen,
                state,
                instances,
                releases,
                animate,
                t,
                vec![egui::Event::PointerMoved(list_pos), wheel_down()],
            );
            t += 0.016;
        }
        for _ in 0..20 {
            let _ = render_resources(ctx, screen, state, instances, releases, animate, t, vec![]);
            t += 0.016;
        }
        let (_, _, offset) =
            render_resources(ctx, screen, state, instances, releases, animate, t, vec![]);
        (t + 0.016, offset)
    }

    /// 无头跑真页：滚下去后点「返回顶部」，偏移按缓出逐帧降回 0；动画中再点从
    /// 当前位置重起；跑完后按钮置灰，用户还能照常往下滚。页码与动作都不动。
    #[test]
    fn the_back_to_top_button_glides_the_list_home() {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::new(900.0, 700.0));
        let instances = vec!["1.20.1".to_string()];
        let releases: Vec<crate::versions::Entry> = Vec::new();
        let mut state = resources_fixture();

        // 第 0 帧：列表在顶端，按钮置灰。
        let (action, button, top_offset) =
            render_resources(&ctx, screen, &mut state, &instances, &releases, true, 0.0, vec![]);
        assert!(action.is_none());
        assert_eq!(top_offset, 0.0);
        assert!(state.scroll_top.is_none());
        let center = button.expect("分页栏里该有「返回顶部」").center();

        // 顶端点它不该有反应。
        let _ = render_resources(
            &ctx,
            screen,
            &mut state,
            &instances,
            &releases,
            true,
            0.1,
            vec![egui::Event::PointerMoved(center), primary_click(true, center)],
        );
        let (action, _, _) = render_resources(
            &ctx,
            screen,
            &mut state,
            &instances,
            &releases,
            true,
            0.2,
            vec![primary_click(false, center)],
        );
        assert!(action.is_none());
        assert!(
            state.scroll_top.is_none(),
            "列表在顶端时按钮该是灰的，点了不该起动画"
        );

        // 滚下去一段。
        let (mut t, scrolled) = scroll_resources_down(
            &ctx,
            screen,
            &mut state,
            &instances,
            &releases,
            true,
            0.3,
        );
        assert!(scrolled > 20.0, "滚轮该把列表滚下去一段，实际偏移 {scrolled}");
        assert!(state.scroll_top.is_none());

        // 点「返回顶部」：点的那一帧只记下动画，列表还没动。
        let (_, button, _) =
            render_resources(&ctx, screen, &mut state, &instances, &releases, true, t, vec![]);
        t += 0.016;
        let center = button.expect("滚下去之后按钮该还在").center();
        let _ = render_resources(
            &ctx,
            screen,
            &mut state,
            &instances,
            &releases,
            true,
            t,
            vec![egui::Event::PointerMoved(center)],
        );
        t += 0.016;
        let _ = render_resources(
            &ctx,
            screen,
            &mut state,
            &instances,
            &releases,
            true,
            t,
            vec![primary_click(true, center)],
        );
        t += 0.016;
        let (action, _, off_click) = render_resources(
            &ctx,
            screen,
            &mut state,
            &instances,
            &releases,
            true,
            t,
            vec![primary_click(false, center)],
        );
        t += 0.016;
        assert!(action.is_none(), "「返回顶部」不该触发搜索或翻页");
        assert_eq!(state.offset, 20, "回顶不该改当前页码");
        assert_eq!(off_click, scrolled, "点的那一帧列表还没动");
        let anim = state.scroll_top.expect("滚离顶端之后点按钮该起一段回顶动画");
        assert!(
            (anim.from - scrolled).abs() < 1.0,
            "起点该取点击瞬间的实际偏移：{} vs {scrolled}",
            anim.from
        );
        assert!(
            (SCROLL_TOP_MIN_SECS..=SCROLL_TOP_MAX_SECS).contains(&anim.duration),
            "时长该夹在 0.22–0.38 秒，实际 {}",
            anim.duration
        );

        // 动画跑三帧：偏移该逐帧下降，按钮仍亮着。
        let mut last = anim.from;
        let mut mid_offsets = Vec::new();
        for _ in 0..3 {
            let (_, _, off) =
                render_resources(&ctx, screen, &mut state, &instances, &releases, true, t, vec![]);
            t += 0.016;
            assert!(off < last, "动画该逐帧下降：{last} -> {off}");
            assert!(off > 0.0);
            last = off;
            mid_offsets.push(off);
        }
        assert!(
            *mid_offsets.last().unwrap() > 0.5,
            "第三帧时还该离顶端一段，按钮仍可点，实际 {:?}",
            mid_offsets.last()
        );
        assert!(state.scroll_top.is_some(), "动画进行中状态该还在");

        // 动画中途再点一次：从当前位置重新起一段，不跳回原来的起点。
        let (_, button, _) =
            render_resources(&ctx, screen, &mut state, &instances, &releases, true, t, vec![]);
        t += 0.016;
        let center = button.expect("动画中「返回顶部」还该在").center();
        let (_, _, off_before_press) = render_resources(
            &ctx,
            screen,
            &mut state,
            &instances,
            &releases,
            true,
            t,
            vec![egui::Event::PointerMoved(center)],
        );
        t += 0.016;
        assert!(state.scroll_top.is_some(), "指针悬停不该取消动画");
        // 按下按钮那一帧：手按住了指针，动画先让出控制；松开后从当前位置重起。
        let _ = render_resources(
            &ctx,
            screen,
            &mut state,
            &instances,
            &releases,
            true,
            t,
            vec![primary_click(true, center)],
        );
        t += 0.016;
        let (action, _, off_reclick) = render_resources(
            &ctx,
            screen,
            &mut state,
            &instances,
            &releases,
            true,
            t,
            vec![primary_click(false, center)],
        );
        t += 0.016;
        assert!(action.is_none());
        assert_eq!(off_reclick, off_before_press, "重起前列表不该跳");
        let anim2 = state.scroll_top.expect("动画中再点该重新起一段");
        assert!(
            (anim2.from - off_before_press).abs() < 1.0,
            "重起该从当前位置出发：{} vs {off_before_press}",
            anim2.from
        );
        assert!(anim2.from < anim.from, "重起不该跳回原来的起点");
        assert!(anim2.started > anim.started, "重起该刷新起始时刻");

        // 一路跑到动画结束：偏移单调下降，半程已走过一半以上，结束后钉在 0。
        let mut samples: Vec<(f32, f32)> = Vec::new();
        let mut finished = false;
        for _ in 0..40 {
            let (_, _, off) =
                render_resources(&ctx, screen, &mut state, &instances, &releases, true, t, vec![]);
            let elapsed = (t - anim2.started) as f32;
            t += 0.016;
            samples.push((elapsed, off));
            if state.scroll_top.is_none() {
                assert_eq!(off, 0.0, "动画结束后偏移该钉在 0，实际 {off}");
                finished = true;
                break;
            }
            assert!(off > 0.0, "没走完之前偏移该还在 0 以上，实际 {off}");
        }
        assert!(finished, "回顶动画该在 0.38 秒内走完");
        let moving = samples.iter().filter(|(_, off)| *off > 0.5).count();
        assert!(
            moving >= 5,
            "该是一段逐帧推进的动画，不是一两帧跳完；有效帧 {moving}"
        );
        let mut prev = anim2.from;
        for (_, off) in &samples {
            assert!(*off <= prev + 0.01, "偏移该单调下降：{prev} -> {off}");
            prev = *off;
        }
        let half = samples
            .iter()
            .min_by(|a, b| {
                (a.0 - anim2.duration * 0.5)
                    .abs()
                    .total_cmp(&(b.0 - anim2.duration * 0.5).abs())
            })
            .unwrap();
        assert!(
            half.1 < anim2.from * 0.5,
            "缓出该在前半段走过一半以上距离：半程剩 {} / 起点 {}",
            half.1,
            anim2.from
        );
        assert_eq!(state.offset, 20, "整段动画都不该改当前页码");
        assert!(state.scroll_top.is_none(), "动画结束后状态该清干净");

        // 回到顶端后按钮重新置灰：再点不该起动画。
        let (_, button, off_top) =
            render_resources(&ctx, screen, &mut state, &instances, &releases, true, t, vec![]);
        t += 0.016;
        assert_eq!(off_top, 0.0);
        let center = button.expect("回顶之后「返回顶部」还该在").center();
        let _ = render_resources(
            &ctx,
            screen,
            &mut state,
            &instances,
            &releases,
            true,
            t,
            vec![egui::Event::PointerMoved(center)],
        );
        t += 0.016;
        let _ = render_resources(
            &ctx,
            screen,
            &mut state,
            &instances,
            &releases,
            true,
            t,
            vec![primary_click(true, center)],
        );
        t += 0.016;
        let _ = render_resources(
            &ctx,
            screen,
            &mut state,
            &instances,
            &releases,
            true,
            t,
            vec![primary_click(false, center)],
        );
        t += 0.016;
        assert!(
            state.scroll_top.is_none(),
            "回到顶端后按钮该重新置灰，点了不该再起动画"
        );

        // 动画结束后再往下滚：照常跟手，不会被拉回顶部。
        let list_pos = egui::pos2(450.0, 260.0);
        for _ in 0..10 {
            let _ = render_resources(
                &ctx,
                screen,
                &mut state,
                &instances,
                &releases,
                true,
                t,
                vec![egui::Event::PointerMoved(list_pos), wheel_down()],
            );
            t += 0.016;
        }
        for _ in 0..15 {
            let _ = render_resources(&ctx, screen, &mut state, &instances, &releases, true, t, vec![]);
            t += 0.016;
        }
        let (_, _, after) =
            render_resources(&ctx, screen, &mut state, &instances, &releases, true, t, vec![]);
        assert!(after > 20.0, "回顶动画结束后该能照常往下滚，实际偏移 {after}");
        assert!(state.scroll_top.is_none(), "手动滚动不该再起回顶动画");
        assert_eq!(state.offset, 20, "整段过程都不该改当前页码");
    }

    /// 动画期间用户主动滚轮：取消回顶，把滚动控制权还给用户，之后不被拉回。
    #[test]
    fn user_scrolling_cancels_the_return_to_top_animation() {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::new(900.0, 700.0));
        let instances = vec!["1.20.1".to_string()];
        let releases: Vec<crate::versions::Entry> = Vec::new();
        let mut state = resources_fixture();

        let (mut t, scrolled) = scroll_resources_down(
            &ctx,
            screen,
            &mut state,
            &instances,
            &releases,
            true,
            0.0,
        );
        let (_, button, _) =
            render_resources(&ctx, screen, &mut state, &instances, &releases, true, t, vec![]);
        t += 0.016;
        let center = button.expect("分页栏里该有「返回顶部」").center();
        let _ = render_resources(
            &ctx,
            screen,
            &mut state,
            &instances,
            &releases,
            true,
            t,
            vec![egui::Event::PointerMoved(center)],
        );
        t += 0.016;
        let _ = render_resources(
            &ctx,
            screen,
            &mut state,
            &instances,
            &releases,
            true,
            t,
            vec![primary_click(true, center)],
        );
        t += 0.016;
        let _ = render_resources(
            &ctx,
            screen,
            &mut state,
            &instances,
            &releases,
            true,
            t,
            vec![primary_click(false, center)],
        );
        t += 0.016;
        assert!(state.scroll_top.is_some(), "点完该起一段回顶动画");

        // 动画先跑两帧。
        let _ = render_resources(&ctx, screen, &mut state, &instances, &releases, true, t, vec![]);
        t += 0.016;
        let (_, _, mid) =
            render_resources(&ctx, screen, &mut state, &instances, &releases, true, t, vec![]);
        t += 0.016;
        assert!(mid < scrolled, "动画该已经往下走了：{scrolled} -> {mid}");
        assert!(state.scroll_top.is_some());

        // 用户滚轮：这一帧取消动画，滚动区照常吃下用户的滚动。
        let list_pos = egui::pos2(450.0, 260.0);
        let (_, _, after_wheel) = render_resources(
            &ctx,
            screen,
            &mut state,
            &instances,
            &releases,
            true,
            t,
            vec![egui::Event::PointerMoved(list_pos), wheel_down()],
        );
        t += 0.016;
        assert!(
            state.scroll_top.is_none(),
            "用户滚轮之后该取消回顶动画，不再和用户抢滚动"
        );
        assert!(
            after_wheel >= mid,
            "取消后该由用户的滚动说了算：{mid} -> {after_wheel}"
        );

        // 再空跑几帧：不会被拉回顶部。
        for _ in 0..10 {
            let _ = render_resources(&ctx, screen, &mut state, &instances, &releases, true, t, vec![]);
            t += 0.016;
        }
        let (_, _, settled) =
            render_resources(&ctx, screen, &mut state, &instances, &releases, true, t, vec![]);
        assert!(state.scroll_top.is_none());
        assert!(settled > 0.0, "取消后不该被拉回顶部，实际偏移 {settled}");
    }

    /// 关掉界面动画时保持原来的一跳到位：点完下一帧偏移直接是 0，状态清掉。
    #[test]
    fn without_ui_animation_the_back_to_top_button_still_jumps_home() {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::new(900.0, 700.0));
        let instances = vec!["1.20.1".to_string()];
        let releases: Vec<crate::versions::Entry> = Vec::new();
        let mut state = resources_fixture();

        let (mut t, scrolled) = scroll_resources_down(
            &ctx,
            screen,
            &mut state,
            &instances,
            &releases,
            false,
            0.0,
        );
        assert!(scrolled > 20.0, "滚轮该把列表滚下去一段，实际偏移 {scrolled}");
        let (_, button, _) =
            render_resources(&ctx, screen, &mut state, &instances, &releases, false, t, vec![]);
        t += 0.016;
        let center = button.expect("分页栏里该有「返回顶部」").center();
        let _ = render_resources(
            &ctx,
            screen,
            &mut state,
            &instances,
            &releases,
            false,
            t,
            vec![egui::Event::PointerMoved(center)],
        );
        t += 0.016;
        let _ = render_resources(
            &ctx,
            screen,
            &mut state,
            &instances,
            &releases,
            false,
            t,
            vec![primary_click(true, center)],
        );
        t += 0.016;
        let (action, _, _) = render_resources(
            &ctx,
            screen,
            &mut state,
            &instances,
            &releases,
            false,
            t,
            vec![primary_click(false, center)],
        );
        t += 0.016;
        assert!(action.is_none());
        let anim = state.scroll_top.expect("点完该记下一段零时长的回顶");
        assert_eq!(anim.duration, 0.0, "关掉界面动画时时长该是 0");
        let (_, _, off) =
            render_resources(&ctx, screen, &mut state, &instances, &releases, false, t, vec![]);
        assert_eq!(off, 0.0, "关掉界面动画时下一帧该直接到顶");
        assert!(state.scroll_top.is_none(), "一跳到位后状态该清干净");
        assert_eq!(state.offset, 20, "回顶不该改当前页码");
    }

    /// 五类资源的结果列表共用同一条分页栏：每一类都该画出「返回顶部」。
    #[test]
    fn every_resource_kind_gets_the_back_to_top_button() {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::new(900.0, 700.0));
        let instances = vec!["1.20.1".to_string()];
        let releases: Vec<crate::versions::Entry> = Vec::new();
        for kind in ProjectKind::ALL {
            let mut state = State {
                open: true,
                searched: Some(kind),
                kind,
                total: 5,
                hits: vec![hit("mod-0", "测试项目", "test")],
                ..State::default()
            };
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(0.0),
                    predicted_dt: 1.0 / 60.0,
                    ..Default::default()
                },
                |ui| {
                    let _ = page(
                        ui,
                        &mut state,
                        Targets {
                            instances: &instances,
                            worlds: &[],
                            releases: &releases,
                        },
                        None,
                        None,
                        false,
                        None,
                    );
                },
            );
            out.textures_delta.clear();
            let mut texts = Vec::new();
            for clipped in &out.shapes {
                painted_texts(&clipped.shape, clipped.clip_rect, &mut texts);
            }
            assert!(
                texts.iter().any(|(text, _)| text == "返回顶部"),
                "{kind:?} 的结果列表没画出「返回顶部」"
            );
        }
    }

    /// 造一份最小的游戏目录：三份有清单的实例，外加一份目录都不存在的「坏清单」。
    ///
    /// - `26.3-Fabric`：Fabric 实例，游戏 1.21.1
    /// - `1.20.1-Forge`：Forge 实例，游戏 1.20.1
    /// - `原版 26.3`：没有加载器标记，游戏 26.3
    /// - `坏清单`：清单读不出来（认不出游戏版本与加载器）
    fn detail_instances_fixture() -> aicraft_core::testutil::TempDir {
        let dir = aicraft_core::testutil::fresh_dir("detail-target");
        let write = |name: &str, json: &str| {
            let d = dir.join("versions").join(name);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join(format!("{name}.json")), json).unwrap();
        };
        write(
            "26.3-Fabric",
            r#"{"id":"26.3-Fabric","libraries":[{"name":"net.fabricmc:intermediary:1.21.1"}],"_aicraftLoader":{"kind":"fabric","version":"0.16.0"}}"#,
        );
        write(
            "1.20.1-Forge",
            r#"{"id":"1.20.1-Forge","_aicraftLoader":{"kind":"forge","version":"47.2.0"}}"#,
        );
        write("原版 26.3", r#"{"id":"26.3"}"#);
        dir
    }

    /// 无头跑详情页的一帧：返回（动作、画出来的文字与矩形）。
    fn render_detail(
        ctx: &egui::Context,
        screen: egui::Rect,
        state: &mut State,
        instances: &[String],
        worlds: &[String],
        time: f64,
        events: Vec<egui::Event>,
    ) -> (Option<Action>, Vec<(String, egui::Rect)>) {
        let mut action = None;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                predicted_dt: 1.0 / 60.0,
                events,
                ..Default::default()
            },
            |ui| {
                action = page(
                    ui,
                    state,
                    Targets {
                        instances,
                        worlds,
                        releases: &[],
                    },
                    None,
                    None,
                    false,
                    None,
                );
            },
        );
        out.textures_delta.clear();
        let mut texts = Vec::new();
        for clipped in &out.shapes {
            painted_texts(&clipped.shape, clipped.clip_rect, &mut texts);
        }
        (action, texts)
    }

    /// 在 `pos` 上点一下：按下帧、松开帧各跑一次，返回（下一帧时刻、松开帧的动作、松开帧的文字）。
    #[allow(clippy::too_many_arguments)]
    fn click_detail(
        ctx: &egui::Context,
        screen: egui::Rect,
        state: &mut State,
        instances: &[String],
        worlds: &[String],
        time: f64,
        pos: egui::Pos2,
    ) -> (f64, Option<Action>, Vec<(String, egui::Rect)>) {
        let _ = render_detail(
            ctx,
            screen,
            state,
            instances,
            worlds,
            time,
            vec![egui::Event::PointerMoved(pos), primary_click(true, pos)],
        );
        let (action, texts) = render_detail(
            ctx,
            screen,
            state,
            instances,
            worlds,
            time + 0.016,
            vec![primary_click(false, pos)],
        );
        (time + 0.032, action, texts)
    }

    /// 详情页里换实例：钉住新目标、清掉旧实例的存档、不动来路与页码；
    /// 版本提示按新实例的清单重算，手选筛选与分组开合全部清掉，
    /// 置顶哪一版、匹配谁、默认展开哪组都跟着变；认不出清单的实例不反复读盘。
    #[test]
    fn switching_the_instance_retargets_the_detail_hints_and_clears_manual_filters() {
        let dir = detail_instances_fixture();
        let mut view = DetailView::new("p".to_string(), "Sodium".to_string());
        view.versions = Some(vec![
            version("4.0-fabric-1.21.1", &["fabric"], &["1.21.1"]),
            version("3.9-fabric-1.21.1", &["fabric"], &["1.21.1"]),
            version("3.8-forge-1.20.1", &["forge"], &["1.20.1"]),
            version("3.7-forge-1.20.1", &["forge"], &["1.20.1"]),
            version("3.6-vanilla-26.3", &["fabric", "forge"], &["26.3"]),
        ]);
        let mut state = State {
            open: true,
            kind: ProjectKind::Mod,
            searched: Some(ProjectKind::Mod),
            offset: 20,
            total: 40,
            target: Some("26.3-Fabric".to_string()),
            world: Some("旧存档".to_string()),
            came_from: Some("26.3-Fabric".to_string()),
            detail: Some(view),
            ..State::default()
        };

        // 第一帧：提示还是空的，按当前目标读盘补上。
        state.sync_detail_hints(&dir);
        {
            let view = state.detail.as_ref().unwrap();
            assert_eq!(view.hint_target.as_deref(), Some("26.3-Fabric"));
            assert_eq!(view.game_hint.as_deref(), Some("1.21.1"));
            assert_eq!(view.loader_hint, Some(LoaderKind::Fabric));
            assert_eq!(
                view.pinned_version().map(|v| v.version_number.as_str()),
                Some("4.0-fabric-1.21.1")
            );
            assert!(view.group_open("1.21.1"));
            assert!(!view.group_open("1.20.1"));
            let fabric_1211 = version("x", &["fabric"], &["1.21.1"]);
            let forge_1201 = version("x", &["forge"], &["1.20.1"]);
            assert!(view.matches_game(&fabric_1211));
            assert!(view.matches_loader(&fabric_1211));
            assert!(!view.matches_game(&forge_1201));
            assert!(!view.matches_loader(&forge_1201));
        }

        // 玩家手选了别的版本与加载器、亲手推开了别的组：推荐暂时按手选走。
        {
            let view = state.detail.as_mut().unwrap();
            view.game_version = Some("1.20.1".to_string());
            view.loader = Some(LoaderKind::Forge);
            view.toggled.insert("1.21.1".to_string(), false);
            view.toggled.insert("1.20.1".to_string(), true);
            assert_eq!(
                view.pinned_version().map(|v| v.version_number.as_str()),
                Some("3.8-forge-1.20.1")
            );
            assert!(view.group_open("1.20.1"));
        }

        // 详情页里改选另一份实例。
        state.choose_target("1.20.1-Forge");
        assert_eq!(state.target.as_deref(), Some("1.20.1-Forge"));
        assert_eq!(state.pinned_target.as_deref(), Some("1.20.1-Forge"));
        assert_eq!(state.world, None, "换了实例，旧实例的存档不能留着");
        assert_eq!(state.came_from.as_deref(), Some("26.3-Fabric"), "来路不动");
        assert_eq!(state.offset, 20, "换目标不该动页码");
        assert_eq!(state.searched, Some(ProjectKind::Mod), "换目标不该触发重搜");
        // 动作只改了目标，提示由随后的同步重算（和 main.rs 的 PickTarget 分支一样）。
        state.sync_detail_hints(&dir);
        {
            let view = state.detail.as_ref().unwrap();
            assert_eq!(view.hint_target.as_deref(), Some("1.20.1-Forge"));
            assert_eq!(view.game_hint.as_deref(), Some("1.20.1"));
            assert_eq!(view.loader_hint, Some(LoaderKind::Forge));
            assert_eq!(view.game_version, None, "手选的版本筛选该清掉");
            assert_eq!(view.loader, None, "手选的加载器筛选该清掉");
            assert!(view.toggled.is_empty(), "手动开合过的分组该恢复默认");
            assert_eq!(
                view.pinned_version().map(|v| v.version_number.as_str()),
                Some("3.8-forge-1.20.1")
            );
            assert!(view.group_open("1.20.1"));
            assert!(!view.group_open("1.21.1"));
            let fabric_1211 = version("x", &["fabric"], &["1.21.1"]);
            let forge_1201 = version("x", &["forge"], &["1.20.1"]);
            assert!(view.matches_game(&forge_1201));
            assert!(view.matches_loader(&forge_1201));
            assert!(!view.matches_game(&fabric_1211));
            assert!(!view.matches_loader(&fabric_1211));
        }
        // 钉住之后，主页选的是谁都不再把目标带走。
        state.pick_target(
            &["26.3-Fabric".to_string(), "1.20.1-Forge".to_string()],
            Some("26.3-Fabric"),
        );
        assert_eq!(state.target.as_deref(), Some("1.20.1-Forge"));

        // 原版实例：没有加载器提示，只按游戏版本置顶（不挑加载器）。
        state.choose_target("原版 26.3");
        state.sync_detail_hints(&dir);
        {
            let view = state.detail.as_ref().unwrap();
            assert_eq!(view.hint_target.as_deref(), Some("原版 26.3"));
            assert_eq!(view.game_hint.as_deref(), Some("26.3"));
            assert_eq!(view.loader_hint, None);
            assert_eq!(
                view.pinned_version().map(|v| v.version_number.as_str()),
                Some("3.6-vanilla-26.3")
            );
            assert!(view.group_open("26.3"));
        }

        // 认不出清单的实例：提示留空，但记下属于它；同一目标下不反复读盘。
        state.choose_target("坏清单");
        state.sync_detail_hints(&dir);
        {
            let view = state.detail.as_ref().unwrap();
            assert_eq!(view.hint_target.as_deref(), Some("坏清单"));
            assert_eq!(view.game_hint, None);
            assert_eq!(view.loader_hint, None);
            assert_eq!(
                view.pinned_version().map(|v| v.version_number.as_str()),
                Some("4.0-fabric-1.21.1"),
                "认不出版本时不限制游戏版本，第一条可见版本置顶"
            );
        }
        // 清单后来补好了：同一目标下不该再读盘，提示仍是空的。
        let broken = dir.join("versions").join("坏清单");
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(
            broken.join("坏清单.json"),
            r#"{"id":"1.21.1","_aicraftLoader":{"kind":"fabric","version":"0.16.0"}}"#,
        )
        .unwrap();
        state.sync_detail_hints(&dir);
        assert_eq!(
            state.detail.as_ref().unwrap().game_hint,
            None,
            "同一份实例的提示已经算过，不该每帧重读盘"
        );
        // 换到别的实例再换回来，才会按新清单重算。
        state.choose_target("26.3-Fabric");
        state.sync_detail_hints(&dir);
        state.choose_target("坏清单");
        state.sync_detail_hints(&dir);
        assert_eq!(state.detail.as_ref().unwrap().game_hint.as_deref(), Some("1.21.1"));

        // 实例全被删了（target 退成 None）：旧提示不再属于任何人，清一次；
        // 之后玩家手选的筛选不会再被每帧清掉。
        state.target = None;
        state.detail.as_mut().unwrap().loader = Some(LoaderKind::Fabric);
        state.sync_detail_hints(&dir);
        {
            let view = state.detail.as_ref().unwrap();
            assert_eq!(view.hint_target, None);
            assert_eq!(view.game_hint, None);
            assert_eq!(view.loader_hint, None);
            assert_eq!(view.loader, None, "旧实例的手选筛选跟着一起放开");
        }
        state.detail.as_mut().unwrap().loader = Some(LoaderKind::Fabric);
        state.sync_detail_hints(&dir);
        assert_eq!(
            state.detail.as_ref().unwrap().loader,
            Some(LoaderKind::Fabric),
            "没有目标时不该每帧清掉玩家手选的筛选"
        );
    }

    /// 无头跑详情页：筛选行末尾是「安装到 <实例名>」胶囊，点开列出全部已安装实例，
    /// 选另一份实例只报 `PickTarget`（这一帧不改 state）；照 main.rs 处理之后，
    /// 下一帧胶囊文字、置顶版本与默认展开的分组都换成新实例的。
    #[test]
    fn the_detail_page_lets_the_player_pick_another_installed_instance_as_the_target() {
        let dir = detail_instances_fixture();
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::new(900.0, 700.0));
        let instances = vec![
            "26.3-Fabric".to_string(),
            "1.20.1-Forge".to_string(),
            "原版 26.3".to_string(),
        ];
        let mut state = State {
            open: true,
            kind: ProjectKind::Mod,
            searched: Some(ProjectKind::Mod),
            offset: 20,
            total: 40,
            target: Some("26.3-Fabric".to_string()),
            detail: Some(DetailView::new("p".to_string(), "Sodium".to_string())),
            ..State::default()
        };
        {
            let view = state.detail.as_mut().unwrap();
            view.detail = Some(ModDetail {
                id: "p".to_string(),
                slug: "sodium".to_string(),
                title: "Sodium".to_string(),
                description: "desc".to_string(),
                ..Default::default()
            });
            view.versions = Some(vec![
                version("4.0", &["fabric"], &["1.21.1"]),
                version("3.8", &["forge"], &["1.20.1"]),
            ]);
        }
        state.sync_detail_hints(&dir);

        let mut time = 0.0;
        let (action, texts) = render_detail(&ctx, screen, &mut state, &instances, &[], time, vec![]);
        assert!(action.is_none());
        let label = texts
            .iter()
            .find(|(t, _)| t == "安装到 26.3-Fabric")
            .expect("详情页筛选行该有「安装到 26.3-Fabric」胶囊")
            .1;
        let loader = texts
            .iter()
            .find(|(t, _)| t == "全部加载器")
            .expect("加载器胶囊该还在")
            .1;
        let version_label = texts
            .iter()
            .find(|(t, _)| t == "全部版本")
            .expect("版本胶囊该还在")
            .1;
        assert!(
            (label.center().y - loader.center().y).abs() < 1.0,
            "安装到胶囊该和加载器胶囊同一行：{:?} vs {:?}",
            label,
            loader
        );
        assert!(
            (label.center().y - version_label.center().y).abs() < 1.0,
            "安装到胶囊该和版本胶囊同一行：{:?} vs {:?}",
            label,
            version_label
        );
        assert!(
            label.left() > version_label.right(),
            "安装到胶囊该排在版本胶囊右边：{:?} vs {:?}",
            label,
            version_label
        );

        // 玩家手选了一项筛选：换实例之后它该被清掉，推荐不能停在它上面。
        state.detail.as_mut().unwrap().loader = Some(LoaderKind::Fabric);
        time += 0.016;
        let (_, texts) = render_detail(&ctx, screen, &mut state, &instances, &[], time, vec![]);
        let label = texts
            .iter()
            .find(|(t, _)| t == "安装到 26.3-Fabric")
            .expect("手选加载器后「安装到」胶囊该还在")
            .1;

        // 点开「安装到」胶囊。
        time += 0.016;
        let (next, action, _) =
            click_detail(&ctx, screen, &mut state, &instances, &[], time, label.center());
        time = next;
        assert!(action.is_none(), "点开下拉不该直接改目标");
        for _ in 0..30 {
            let _ = render_detail(&ctx, screen, &mut state, &instances, &[], time, vec![]);
            time += 0.016;
        }
        // 浮层里该列出全部已安装实例。
        let (_, texts) = render_detail(&ctx, screen, &mut state, &instances, &[], time, vec![]);
        for name in &instances {
            assert!(
                texts.iter().any(|(t, _)| t == name),
                "下拉里该列出已安装实例「{name}」，实际文字：{:?}",
                texts.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>()
            );
        }
        let option = texts.iter().find(|(t, _)| t == "1.20.1-Forge").unwrap().1;

        // 选「1.20.1-Forge」：只报动作，不改 state。
        time += 0.016;
        let (next, action, _) =
            click_detail(&ctx, screen, &mut state, &instances, &[], time, option.center());
        time = next;
        let action = action.expect("选中另一份实例该报出换目标");
        assert!(
            matches!(&action, Action::PickTarget(name) if name == "1.20.1-Forge"),
            "该报 PickTarget(1.20.1-Forge)，实际：{}",
            action.describe()
        );
        assert_eq!(action.describe(), "资源下载：安装目标改为 1.20.1-Forge");
        assert_eq!(state.target.as_deref(), Some("26.3-Fabric"), "动作报出去之前不该自己改目标");
        assert_eq!(state.offset, 20, "换目标不该动页码");
        assert_eq!(state.searched, Some(ProjectKind::Mod), "换目标不该触发重搜");

        // 跟 main.rs 的 PickTarget 分支一样处理。
        state.choose_target("1.20.1-Forge");
        state.sync_detail_hints(&dir);
        {
            let view = state.detail.as_ref().unwrap();
            assert_eq!(view.loader, None, "手选的加载器筛选该被清掉");
            assert_eq!(view.game_version, None, "手选的版本筛选该被清掉");
            assert_eq!(view.loader_hint, Some(LoaderKind::Forge));
            assert_eq!(view.game_hint.as_deref(), Some("1.20.1"));
            assert_eq!(
                view.pinned_version().map(|v| v.version_number.as_str()),
                Some("3.8"),
                "置顶该换成 Forge 1.20.1 那一版"
            );
            assert!(view.group_open("1.20.1"));
            assert!(!view.group_open("1.21.1"));
        }
        // 下一帧：胶囊文字换成新实例，页面上写着新实例的版本提示。
        let (action, texts) = render_detail(&ctx, screen, &mut state, &instances, &[], time, vec![]);
        assert!(action.is_none());
        assert!(
            texts.iter().any(|(t, _)| t == "安装到 1.20.1-Forge"),
            "胶囊文字该换成新实例，实际文字：{:?}",
            texts.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>()
        );
        assert!(
            !texts.iter().any(|(t, _)| t == "安装到 26.3-Fabric"),
            "旧实例的文字不该还留在胶囊上"
        );
    }

    /// 没有实例时「安装到」胶囊写「暂无可用实例」且不可点；整合包不摆它；
    /// 数据包另有存档胶囊，目标胶囊不再把存档名拼进来。
    #[test]
    fn the_detail_target_combo_is_disabled_without_instances_and_hidden_for_modpacks() {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::new(900.0, 700.0));
        let make = |kind: ProjectKind| {
            let mut view = DetailView::new("p".to_string(), "Sodium".to_string());
            view.detail = Some(ModDetail {
                id: "p".to_string(),
                slug: "sodium".to_string(),
                title: "Sodium".to_string(),
                description: "desc".to_string(),
                ..Default::default()
            });
            view.versions = Some(vec![version("1.0", &["fabric"], &["1.21.1"])]);
            State {
                open: true,
                kind,
                searched: Some(kind),
                detail: Some(view),
                ..State::default()
            }
        };

        // 一份实例都没有：胶囊还在，但写「暂无可用实例」，点它不该有动作。
        let mut state = make(ProjectKind::Mod);
        let (_, texts) = render_detail(&ctx, screen, &mut state, &[], &[], 0.0, vec![]);
        let label = texts
            .iter()
            .find(|(t, _)| t == "暂无可用实例")
            .expect("没有实例时该显示「暂无可用实例」")
            .1;
        assert!(
            !texts.iter().any(|(t, _)| t.starts_with("安装到")),
            "没有目标时不该写「安装到」"
        );
        let mut time = 0.016;
        let (next, action, _) = click_detail(&ctx, screen, &mut state, &[], &[], time, label.center());
        time = next;
        assert!(action.is_none());
        for _ in 0..10 {
            let (a, _) = render_detail(&ctx, screen, &mut state, &[], &[], time, vec![]);
            assert!(a.is_none());
            time += 0.016;
        }
        assert_eq!(state.target, None, "没有实例时不该凭空定一个目标");

        // 整合包：不摆安装目标胶囊，也不写「安装到」或「暂无可用实例」。
        let mut pack = make(ProjectKind::Modpack);
        let (_, texts) = render_detail(
            &ctx,
            screen,
            &mut pack,
            &["26.3-Fabric".to_string()],
            &[],
            1.0,
            vec![],
        );
        assert!(
            !texts
                .iter()
                .any(|(t, _)| t.starts_with("安装到") || t == "暂无可用实例"),
            "整合包不该问装进哪份实例，实际文字：{:?}",
            texts.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>()
        );

        // 数据包：目标胶囊写实例名，存档由独立的存档胶囊显示，不再拼「/ 存档」。
        let mut dp = make(ProjectKind::Datapack);
        dp.target = Some("26.3-Fabric".to_string());
        let (_, texts) = render_detail(
            &ctx,
            screen,
            &mut dp,
            &["26.3-Fabric".to_string()],
            &["新世界".to_string()],
            2.0,
            vec![],
        );
        assert!(
            texts.iter().any(|(t, _)| t == "安装到 26.3-Fabric"),
            "数据包该有安装目标胶囊，实际文字：{:?}",
            texts.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>()
        );
        assert!(texts.iter().any(|(t, _)| t == "新世界"), "数据包该有独立的存档胶囊");
        assert!(
            !texts
                .iter()
                .any(|(t, _)| t.contains("安装到 26.3-Fabric /")),
            "目标胶囊不再把存档名拼进来"
        );
    }


    /// 一颗筛选胶囊的按钮矩形与浮层矩形（没画/没展开为 `None`）。
    type DetailFilterRect = (&'static str, Option<egui::Rect>, Option<egui::Rect>);
    /// 画出来的一批文字与矩形。
    type DetailTexts = Vec<(String, egui::Rect)>;
    /// 详情页一帧的观测结果：动作、画出来的文字、四颗筛选胶囊的矩形。
    type DetailProbe = (Option<Action>, DetailTexts, Vec<DetailFilterRect>);
    /// 详情页点一下并等动画走完之后的观测结果，外加下一次可用的时刻。
    type DetailClickProbe = (f64, Option<Action>, DetailTexts, Vec<DetailFilterRect>);

    /// 详情页无头跑一帧：返回（动作、画出来的文字、四颗筛选胶囊的按钮矩形与浮层矩形）。
    ///
    /// 按钮矩形取主题记下的 `combo-button-rect`，浮层矩形取 egui 的区域记忆
    /// （没展开过为 `None`）。按钮或浮层没画出来时对应项为 `None`。
    fn detail_filter_rects(
        ctx: &egui::Context,
        screen: egui::Rect,
        state: &mut State,
        instances: &[String],
        worlds: &[String],
        time: f64,
        events: Vec<egui::Event>,
    ) -> DetailProbe {
        let mut action = None;
        let mut ids: Vec<(&'static str, egui::Id)> = Vec::new();
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                predicted_dt: 1.0 / 60.0,
                events,
                ..Default::default()
            },
            |ui| {
                ids = [
                    "res-detail-loader",
                    "res-detail-version",
                    "res-detail-world",
                    "res-detail-target",
                ]
                .into_iter()
                .map(|salt| (salt, ui.make_persistent_id(salt)))
                .collect();
                action = page(
                    ui,
                    state,
                    Targets {
                        instances,
                        worlds,
                        releases: &[],
                    },
                    None,
                    None,
                    false,
                    None,
                );
            },
        );
        out.textures_delta.clear();
        let mut texts = Vec::new();
        for clipped in &out.shapes {
            painted_texts(&clipped.shape, clipped.clip_rect, &mut texts);
        }
        let rects = ids
            .into_iter()
            .map(|(salt, _)| {
                // 主题在测试构建里把每颗胶囊本帧的按钮矩形与浮层矩形记在临时数据里；
                // 浮层收起时记的是 `None`，所以这里不会读到上一次展开留下的旧矩形。
                let button =
                    ctx.data(|d| d.get_temp::<egui::Rect>(egui::Id::NULL.with(("combo-button-rect", salt))));
                let popup = ctx.data(|d| {
                    d.get_temp::<Option<egui::Rect>>(egui::Id::NULL.with(("combo-popup-rect", salt)))
                        .flatten()
                });
                (salt, button, popup)
            })
            .collect();
        (action, texts, rects)
    }

    /// 在详情页的 `pos` 上点一下（按下帧 + 松开帧），再空跑 30 帧让下拉动画走完。
    #[allow(clippy::too_many_arguments)]
    fn click_detail_and_settle(
        ctx: &egui::Context,
        screen: egui::Rect,
        state: &mut State,
        instances: &[String],
        worlds: &[String],
        mut time: f64,
        pos: egui::Pos2,
    ) -> DetailClickProbe {
        let _ = detail_filter_rects(
            ctx,
            screen,
            state,
            instances,
            worlds,
            time,
            vec![egui::Event::PointerMoved(pos), primary_click(true, pos)],
        );
        time += 0.016;
        let _ = detail_filter_rects(
            ctx,
            screen,
            state,
            instances,
            worlds,
            time,
            vec![primary_click(false, pos)],
        );
        for _ in 0..30 {
            time += 0.016;
            let _ = detail_filter_rects(ctx, screen, state, instances, worlds, time, vec![]);
        }
        time += 0.016;
        let (action, texts, rects) =
            detail_filter_rects(ctx, screen, state, instances, worlds, time, vec![]);
        (time + 0.016, action, texts, rects)
    }

    /// 详情页真实布局：加载器 / 版本 / 安装到 / 存档四颗筛选胶囊展开后，浮层左右沿
    /// 与宽度都和胶囊对齐；「全部版本」里放一条超长版本号也不会把浮层撑到右边
    /// 「安装到」胶囊下面；菜单项、居中标签的字心与胶囊中线共线。
    #[test]
    fn detail_filter_popups_line_up_with_their_capsules() {
        let dir = detail_instances_fixture();
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        crate::theme::install(&ctx, aicraft_core::settings::ThemeColor::default());
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::new(900.0, 700.0));
        let long_version = "26.3-super-long-snapshot-version-for-alignment";
        let long_instance = "26.3-Fabric-超长实例名字测试";
        let instances = vec![
            "26.3-Fabric".to_string(),
            "1.20.1-Forge".to_string(),
            long_instance.to_string(),
        ];
        let mut state = State {
            open: true,
            kind: ProjectKind::Mod,
            searched: Some(ProjectKind::Mod),
            target: Some("26.3-Fabric".to_string()),
            detail: Some(DetailView::new("p".to_string(), "Sodium".to_string())),
            ..State::default()
        };
        {
            let view = state.detail.as_mut().unwrap();
            view.detail = Some(ModDetail {
                id: "p".to_string(),
                slug: "sodium".to_string(),
                title: "Sodium".to_string(),
                description: "desc".to_string(),
                ..Default::default()
            });
            view.versions = Some(vec![
                version("4.0", &["fabric"], &[long_version]),
                version("3.8", &["forge"], &["1.20.1"]),
            ]);
        }
        state.sync_detail_hints(&dir);

        let assert_aligned = |button: egui::Rect, popup: egui::Rect, what: &str| {
            assert!(
                (popup.left() - button.left()).abs() <= 0.5,
                "{what}：浮层左沿该和胶囊左沿对齐：浮层 {popup:?}，胶囊 {button:?}"
            );
            assert!(
                (popup.width() - button.width()).abs() <= 0.5,
                "{what}：浮层该和胶囊等宽：浮层 {popup:?}，胶囊 {button:?}"
            );
            assert!(
                (popup.right() - button.right()).abs() <= 0.5,
                "{what}：浮层右沿该和胶囊右沿对齐：浮层 {popup:?}，胶囊 {button:?}"
            );
        };
        let rect_of = |rects: &[DetailFilterRect], salt: &str| -> (Option<egui::Rect>, Option<egui::Rect>) {
            let (_, button, popup) = rects
                .iter()
                .find(|(s, _, _)| *s == salt)
                .unwrap_or_else(|| panic!("该查得到胶囊 {salt}"));
            (*button, *popup)
        };
        let text_rect = |texts: &[(String, egui::Rect)], wanted: &str| -> egui::Rect {
            texts
                .iter()
                .find(|(s, _)| s == wanted)
                .unwrap_or_else(|| {
                    panic!(
                        "该画出「{wanted}」，实际文字：{:?}",
                        texts.iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>()
                    )
                })
                .1
        };
        // 同一个版本号 / 实例名在页面上可能不止一处（版本行里也有），取浮层里的那一份。
        let text_in_popup = |texts: &[(String, egui::Rect)], popup: egui::Rect, wanted: &str| -> egui::Rect {
            texts
                .iter()
                .filter(|(s, _)| s == wanted)
                .map(|(_, r)| *r)
                // 整块文字矩形都要落在浮层里：页面上的同名文字可能横穿浮层区域，
                // 但不会被截进浮层边框里。
                .find(|r| {
                    r.left() >= popup.left() - 0.5
                        && r.right() <= popup.right() + 0.5
                        && r.top() >= popup.top() - 0.5
                        && r.bottom() <= popup.bottom() + 0.5
                })
                .unwrap_or_else(|| {
                    panic!(
                        "浮层 {popup:?} 里该有完整的「{wanted}」文字，浮层里的文字：{:?}",
                        texts
                            .iter()
                            .filter(|(_, r)| popup.contains(r.center()))
                            .map(|(s, r)| (s.as_str(), *r))
                            .collect::<Vec<_>>()
                    )
                })
        };

        let mut time = 0.0;
        let (action, texts, rects) =
            detail_filter_rects(&ctx, screen, &mut state, &instances, &[], time, vec![]);
        assert!(action.is_none());
        let style = ctx.style_of(egui::Theme::Light).spacing.clone();
        let pad = style.button_padding.x;
        let arrow_w = style.icon_width;
        let loader_btn = rect_of(&rects, "res-detail-loader").0.expect("加载器胶囊该画出来");
        let version_btn = rect_of(&rects, "res-detail-version").0.expect("版本胶囊该画出来");
        let target_btn = rect_of(&rects, "res-detail-target").0.expect("安装到胶囊该画出来");
        assert!((loader_btn.width() - 112.0).abs() < 0.5, "加载器胶囊该仍是 112 宽：{loader_btn:?}");
        assert!((version_btn.width() - 112.0).abs() < 0.5, "版本胶囊该仍是 112 宽：{version_btn:?}");
        assert!(
            (150.0..=176.0).contains(&target_btn.width()),
            "安装到胶囊宽度该仍在 150–176：{target_btn:?}"
        );

        // 「全部版本」四个字：在 112 宽里放得下居中，字心与胶囊中线重合。
        let version_label = text_rect(&texts, "全部版本");
        assert!(
            (version_label.center().x - version_btn.center().x).abs() <= 0.5,
            "「全部版本」字心该落在胶囊中线 {} 上，实际 {}（标签 {version_label:?}，胶囊 {version_btn:?}）",
            version_btn.center().x,
            version_label.center().x
        );
        // 「安装到 …」：按居中余量定的宽，字心与胶囊中线重合（顶到 176 封顶时允许偏一点）。
        let target_label = text_rect(&texts, "安装到 26.3-Fabric");
        assert!(
            (target_label.center().x - target_btn.center().x).abs() <= 2.0,
            "「安装到」标签该落在胶囊中线 {} 上，实际 {}（标签 {target_label:?}，胶囊 {target_btn:?}）",
            target_btn.center().x,
            target_label.center().x
        );
        // 「全部加载器」五个字：居中会碰箭头，贴着最小缝（4px）往左让，不压箭头。
        let loader_label = text_rect(&texts, "全部加载器");
        let loader_arrow_left = loader_btn.right() - pad - arrow_w;
        assert!(
            loader_label.left() >= loader_btn.left() + pad - 0.5,
            "加载器标签不该越过左内边距：标签 {loader_label:?}，胶囊 {loader_btn:?}"
        );
        assert!(
            (loader_label.right() - (loader_arrow_left - 4.0)).abs() <= 0.5,
            "加载器标签该贴着最小缝（4px）：标签 {loader_label:?}，箭头左沿 {loader_arrow_left}"
        );

        // ---- 加载器胶囊 ----
        time += 0.016;
        let (next, action, _, rects) = click_detail_and_settle(
            &ctx, screen, &mut state, &instances, &[], time, loader_label.center(),
        );
        time = next;
        assert!(action.is_none());
        let (button, popup) = rect_of(&rects, "res-detail-loader");
        let popup = popup.expect("加载器下拉该展开");
        assert_aligned(button.unwrap(), popup, "加载器下拉");

        // 点空白处收起，再开「全部版本」。
        time += 0.016;
        let (next, action, _, _) = click_detail_and_settle(
            &ctx, screen, &mut state, &instances, &[], time, egui::pos2(870.0, 24.0),
        );
        time = next;
        assert!(action.is_none());
        time += 0.016;
        let (next, action, texts, rects) = click_detail_and_settle(
            &ctx, screen, &mut state, &instances, &[], time, version_label.center(),
        );
        time = next;
        assert!(action.is_none());
        let (button, popup) = rect_of(&rects, "res-detail-version");
        let version_btn_now = button.unwrap();
        let popup = popup.expect("版本下拉该展开");
        assert_aligned(version_btn_now, popup, "版本下拉");
        // 超长版本号被截在浮层里，不能把浮层撑到右边「安装到」胶囊下面。
        let long_rect = text_in_popup(&texts, popup, long_version);
        assert!(
            long_rect.left() >= popup.left() && long_rect.right() <= popup.right() + 0.01,
            "超长版本号该留在浮层里：文字 {long_rect:?}，浮层 {popup:?}"
        );
        assert!(
            long_rect.width() <= popup.width() - 14.0 + 1.0,
            "超长版本号该被截断到菜单内容宽度内：文字 {long_rect:?}，浮层 {popup:?}"
        );
        assert!(
            (long_rect.center().x - version_btn_now.center().x).abs() <= 0.5,
            "截断后的版本号字心仍该落在胶囊中线 {} 上，实际 {}（文字 {long_rect:?}）",
            version_btn_now.center().x,
            long_rect.center().x
        );
        let short_rect = text_in_popup(&texts, popup, "1.20.1");
        assert!(
            (short_rect.center().x - version_btn_now.center().x).abs() <= 0.5,
            "版本选项字心该落在胶囊中线 {} 上，实际 {}",
            version_btn_now.center().x,
            short_rect.center().x
        );

        // 点空白处收起，再开「安装到」。
        time += 0.016;
        let (next, action, _, _) = click_detail_and_settle(
            &ctx, screen, &mut state, &instances, &[], time, egui::pos2(870.0, 24.0),
        );
        time = next;
        assert!(action.is_none());
        time += 0.016;
        let (next, action, texts, rects) = click_detail_and_settle(
            &ctx, screen, &mut state, &instances, &[], time, target_label.center(),
        );
        time = next;
        assert!(action.is_none(), "点开安装到下拉不该直接改目标");
        let (button, popup) = rect_of(&rects, "res-detail-target");
        let target_btn_now = button.unwrap();
        let popup = popup.expect("安装到下拉该展开");
        assert_aligned(target_btn_now, popup, "安装到下拉");
        for option in ["1.20.1-Forge", long_instance] {
            let rect = text_in_popup(&texts, popup, option);
            assert!(
                rect.left() >= popup.left() && rect.right() <= popup.right() + 0.01,
                "安装目标选项「{option}」该留在浮层里：文字 {rect:?}，浮层 {popup:?}"
            );
            assert!(
                (rect.center().x - target_btn_now.center().x).abs() <= 0.5,
                "安装目标选项「{option}」字心该落在胶囊中线 {} 上，实际 {}",
                target_btn_now.center().x,
                rect.center().x
            );
        }

        // ---- 数据包：独立的存档胶囊（150 宽）展开后同样与按钮对齐 ----
        let worlds = vec![
            "新世界".to_string(),
            "一个非常长的存档世界名字用于测试截断".to_string(),
        ];
        let mut dp = State {
            open: true,
            kind: ProjectKind::Datapack,
            searched: Some(ProjectKind::Datapack),
            target: Some("26.3-Fabric".to_string()),
            detail: Some(DetailView::new("p".to_string(), "Sodium".to_string())),
            ..State::default()
        };
        {
            let view = dp.detail.as_mut().unwrap();
            view.detail = Some(ModDetail {
                id: "p".to_string(),
                slug: "sodium".to_string(),
                title: "Sodium".to_string(),
                description: "desc".to_string(),
                ..Default::default()
            });
            view.versions = Some(vec![version("4.0", &[], &["1.21.1"])]);
        }
        dp.sync_detail_hints(&dir);
        time += 0.016;
        let (action, texts, rects) =
            detail_filter_rects(&ctx, screen, &mut dp, &instances, &worlds, time, vec![]);
        assert!(action.is_none());
        let world_btn = rect_of(&rects, "res-detail-world").0.expect("存档胶囊该画出来");
        assert!((world_btn.width() - 150.0).abs() < 0.5, "存档胶囊该仍是 150 宽：{world_btn:?}");
        let world_label = text_rect(&texts, "新世界");
        time += 0.016;
        let (_, action, texts, rects) = click_detail_and_settle(
            &ctx, screen, &mut dp, &instances, &worlds, time, world_label.center(),
        );
        assert!(action.is_none());
        let (button, popup) = rect_of(&rects, "res-detail-world");
        let world_btn_now = button.unwrap();
        let popup = popup.expect("存档下拉该展开");
        assert_aligned(world_btn_now, popup, "存档下拉");
        let long_world = text_in_popup(&texts, popup, "一个非常长的存档世界名字用于测试截断");
        assert!(
            long_world.left() >= popup.left() && long_world.right() <= popup.right() + 0.01,
            "超长存档名该留在浮层里：文字 {long_world:?}，浮层 {popup:?}"
        );
        assert!(
            (long_world.center().x - world_btn_now.center().x).abs() <= 0.5,
            "存档选项字心该落在胶囊中线 {} 上，实际 {}",
            world_btn_now.center().x,
            long_world.center().x
        );
    }
}
