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

/// 结果卡片的高度。固定下来，滚动条才不会因为标题长短一跳一跳。
const ROW_H: f32 = 82.0;

/// 卡片左边那块图标的边长。
///
/// 和 `ROW_H` 一起定死：模组图标原始尺寸从 32 到 512 都有，让它们自己撑开
/// 会让列表里的字高低乱跳。
const ICON_SIZE: f32 = 52.0;

/// 图标四个角的圆角。和卡片本身的 10 错开一点，看着才像「嵌在里面」。
const ICON_ROUNDING: u8 = 8;

/// 详情页头部的图标比列表里大一号。
const DETAIL_ICON: f32 = 64.0;

/// 详情页里简介正文最多占多高。再长就让它在自己的框里滚，
/// 否则一个写了几千字的模组说明会把「所有版本」挤到屏幕外。
const BODY_MAX_H: f32 = 150.0;

/// 简介摊开 / 收起要走多久。
///
/// 和分组展开（`GROUP_ANIM_SECS`）同一个数：两者都在同一张详情页上，
/// 一个快一个慢会显得各走各的。
const BODY_ANIM_SECS: f32 = 0.20;

/// 页面状态（全是界面自己的事，磁盘与网络都不在这儿）。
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
    pub reveal_at: Option<std::time::Instant>,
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
            notice: None,
            icons: icons::Cache::default(),
            detail: None,
            reveal_at: None,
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
}

impl State {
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
    // （`title_slide_at` 是 App 上的一份），这里只把三段折成各自的进度。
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
        return detail_page(ui, state, worlds, releases, busy, animate);
    }

    // ---- 标题行 ----
    let title = theme::slide_progress(head, 0.0, theme::TITLE_SLIDE_SECS);
    theme::title_slide(ui, title, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(state.kind.label()).size(17.0).strong());
            ui.add_space(4.0);
            if theme::refresh_button(ui, !state.loading && busy.is_none())
                .on_hover_text("重新搜索")
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                state.offset = 0;
                action = Some(Action::Search(state.kind));
            }
            ui.add_space(6.0);
            if state.loading {
                ui.spinner();
                ui.label(
                    RichText::new("正在向 Modrinth 查询…")
                        .size(11.0)
                        .color(theme::TEXT_WEAK),
                );
            } else if let Some((text, ok)) = &state.notice {
                ui.label(RichText::new(text).size(11.0).color(if *ok {
                    theme::accent_strong()
                } else {
                    theme::DANGER
                }));
            }
            // 这里不再报「共多少个」：页脚已经用「第 1–20 条」说清了范围，
            // 标题行留给标题本身，两处都报总数反而显得吵。
        });
    });
    ui.add_space(10.0);

    let first = theme::slide_progress(head, theme::TOOLBAR_SLIDE_DELAY, theme::TITLE_SLIDE_SECS);
    theme::title_slide(ui, first, |ui| {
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
                if theme::small_primary_button(
                    ui,
                    "搜索",
                    !state.loading && busy.is_none(),
                    64.0,
                )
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
    });
    ui.add_space(8.0);

    // ---- 第二行：装到哪个实例 + 版本 + 排序 + 分类 ----
    //
    // 分类从第一行挪到这里：它和「安装到 / 版本 / 排序」一样是「把范围收窄」，
    // 排成一行读着顺；第一行就腾出来给关键词和加载器，输入框才够宽。
    //
    // 外面这层是**会换行**的横排：窗口最窄允许 720，数据包那一类还要多一个
    // 「存档」下拉，一行装不下时让最后一组整个掉到下一行，而不是被挤出右边界、
    // 干脆看不见。每一组「灰标签 + 下拉」都用 `group()` 包成**定宽**的一块 ——
    // 不包的话换行可能正好落在标签和它的下拉中间，看着像两个不相干的东西。
    let second = theme::slide_progress(head, theme::TOOLBAR_2_SLIDE_DELAY, theme::TITLE_SLIDE_SECS);
    theme::title_slide(ui, second, |ui| {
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
            let right = ui.max_rect().right();

            // 整合包不往现有实例里装：它是整个实例的蓝图，下载完另起一个。
            // 摆一个「安装到」下拉只会让人以为选中的那个会被改动。
            if state.kind.installs_into_instance() {
                // 数据包那一行还要塞一个「存档」下拉，实例那个框得让点地方，
                // 不然最后那组「分类」会被挤到第二行去。
                let target_w = if state.kind.installs_into_world() {
                    150.0
                } else {
                    180.0
                };
                let has_instances = !instances.is_empty();
                let current = state
                    .target
                    .clone()
                    .unwrap_or_else(|| "（还没有装好的实例）".to_string());
                let group_w = tag_width(ui, "安装到") + tag_gap + target_w;
                group(ui, group_w, |ui| {
                    ui.label(RichText::new("安装到").size(11.5).color(theme::TEXT_WEAK));
                    ui.add_space(2.0);
                    ui.add_enabled_ui(has_instances, |ui| {
                        let combo = theme::combo_centered(
                            ui,
                            "res-target",
                            RichText::new(current).size(12.0),
                            target_w,
                            |ui| {
                                for name in instances {
                                    let picked = state.target.as_deref() == Some(name.as_str());
                                    if theme::combo_item(ui, picked, name).clicked() {
                                        state.target = Some(name.clone());
                                    }
                                }
                            },
                        );
                        theme::hand(combo);
                    });
                });
                if !has_instances {
                    ui.label(
                        RichText::new(format!("先装一个游戏版本，{}才有地方放", state.kind.unit()))
                            .size(11.0)
                            .color(theme::TEXT_FAINT),
                    );
                }

                // 数据包只对某一个存档生效：先挑存档，再说装哪个版本。
                if state.kind.installs_into_world() {
                    let has_worlds = !worlds.is_empty();
                    let current = state
                        .world
                        .clone()
                        .unwrap_or_else(|| "（还没有存档）".to_string());
                    let group_w = tag_width(ui, "存档") + tag_gap + 130.0;
                    group(ui, group_w, |ui| {
                        ui.label(RichText::new("存档").size(11.5).color(theme::TEXT_WEAK));
                        ui.add_space(2.0);
                        ui.add_enabled_ui(has_worlds, |ui| {
                            let combo = theme::combo_centered(
                                ui,
                                "res-world",
                                RichText::new(current).size(12.0),
                                130.0,
                                |ui| {
                                    for name in worlds {
                                        let picked = state.world.as_deref() == Some(name.as_str());
                                        if theme::combo_item(ui, picked, name).clicked() {
                                            state.world = Some(name.clone());
                                        }
                                    }
                                },
                            );
                            theme::hand(combo);
                        });
                    });
                    if !has_worlds {
                        ui.label(
                            RichText::new("先把游戏开一次，存档生成后才有地方放数据包")
                                .size(11.0)
                                .color(theme::TEXT_FAINT),
                        );
                    }
                }
            }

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
                            .hint_text("比如 1.20.1")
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
                    let done = resp.lost_focus() || clicked_out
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
                            theme::combo_value(ui, &mut picked_version, Some(version.clone()), &version);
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
                            if theme::combo_value(ui, &mut state.sort, sort, sort.label()).changed() {
                                dirty = true;
                            }
                        }
                    },
                );
                theme::hand(combo);
            });

            // 「分类」压在这一行的最后，宽度吃掉剩下的那截 —— 右沿于是和上一行的
            // 加载器、下面的卡片落在同一条线上。窗口太窄、剩下的还不够 120 时
            // 整组掉到下一行，而不是被右边界剪掉半截。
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
    let list_out = egui::ScrollArea::vertical()
        .id_salt("resources-list")
        .auto_shrink([false, false])
        .max_height(list_height)
        .show(ui, |ui| {
            if let Some(error) = &state.error {
                theme::card().show(ui, |ui| {
                    ui.label(RichText::new(error).size(12.0).color(theme::DANGER));
                });
                return;
            }
            if state.hits.is_empty() {
                if !state.loading {
                    ui.add_space(40.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new(format!("没有找到符合条件的{}", state.kind.unit()))
                                .size(12.5)
                                .color(theme::TEXT_WEAK),
                        );
                        ui.add_space(4.0);
                        let hint = if state.kind.has_loader() {
                            "换个关键词，或者把版本 / 加载器放宽一点"
                        } else {
                            "换个关键词，或者把版本放宽一点"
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
            egui::Shape::rect_filled(bg, egui::CornerRadius::same(10), theme::card_fill()),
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
        });
    }

    action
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
    worlds: &[String],
    releases: &[crate::versions::Entry],
    busy: Option<&str>,
    animate: bool,
) -> Option<Action> {
    let target = state.target.clone();
    let world = state.world.clone();
    let mut picked_file: Option<ModFile> = None;
    let mut open_url: Option<String> = None;
    let mut action = None;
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
    ui.add_space(10.0);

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
            if let Some(picked) = detail_filters(ui, view, &target, &world, worlds, kind, releases)
            {
                state.world = Some(picked);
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
                        RichText::new("这个筛选下没有版本")
                            .size(12.0)
                            .color(theme::TEXT_WEAK),
                    );
                    ui.add_space(3.0);
                    ui.label(
                        RichText::new("把加载器或游戏版本放宽一点")
                            .size(11.0)
                            .color(theme::TEXT_FAINT),
                    );
                });
            }

            ui.spacing_mut().item_spacing.y = 6.0;
            // 整合包不需要「装进哪个实例」这个前提：它自己长成一个新实例。
            let can_install = (target.is_some() || !kind.installs_into_instance())
                && (world.is_some() || !kind.installs_into_world())
                && busy.is_none();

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
                        .on_hover_text("重新取一次")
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
            state.notice = Some(("还没有可用的实例，先把游戏版本装好".to_string(), false));
        } else if kind.installs_into_world() && world.is_none() {
            state.notice = Some(("还没有存档，先把游戏开一次让它生成".to_string(), false));
        } else if busy.is_some() {
            state.notice = Some(("还有任务在跑，等它结束再装".to_string(), false));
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

        ui.add_space(4.0);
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

        ui.add_space(2.0);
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
        });

        // ---- 正文：默认收起，右边一颗箭头拉开 ----
        //
        // 收起时只留第一行（用 `elide` 收尾），让玩家知道这段介绍大概在说什么，
        // 又不至于把下面的版本列表顶出屏幕。箭头跟分组表头那颗是同一颗三角，
        // 收起朝右、展开朝下，两头是同一个形状转过 90°。
        let body = plain_markdown(detail.body.trim());
        if body_needs_arrow(&body) {
            // 展开进度：0 收起、1 摊开，中间走一段动画。
            //
            // 关掉界面动画时直接给两头，不去问动画管理器 —— 问了的话第一帧
            // 还会停在上次停的地方，关掉动画反而要等它走完。
            // id 里带上项目 id：换一个模组就是一段新动画，不会从上一次的
            // 半开状态接着走。
            let open_t = if animate {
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
            ui.add_space(8.0);
            let row = ui.horizontal(|ui| {
                // 这一行自己算好了宽度（预览 + 4 + 18 = 整行），再把默认的
                // 9 像素间距算进去就会顶出卡片右边一截 —— 卡片是按内容撑宽的，
                // 多出来的那点会连累整张卡变宽。
                ui.spacing_mut().item_spacing.x = 0.0;
                let arrow_room = 22.0;
                let room = (ui.available_width() - arrow_room).max(60.0);
                // 收起时露一行预览，让玩家知道这段介绍在讲什么；摊开之后
                // 正文就在下面，这里再画一遍同一行就重复了，只留箭头。
                let preview = body.lines().next().unwrap_or_default().to_string();
                let galley = elide(
                    ui,
                    &preview,
                    FontId::proportional(11.5),
                    theme::TEXT_WEAK,
                    room,
                );
                let (slot, _) = ui.allocate_exact_size(
                    Vec2::new(room, galley.size().y.max(18.0)),
                    Sense::hover(),
                );
                if open_t < 1.0 {
                    // 收起时露的那行预览跟着正文一起淡出：硬切的话，正文还没
                    // 长出来那一行就先没了，中间会空一拍。
                    ui.scope(|ui| {
                        ui.set_opacity(1.0 - open_t);
                        ui.painter().galley(slot.min, galley, theme::TEXT_WEAK);
                    });
                }
                ui.add_space(4.0);
                // 箭头本身也要能点，所以给它一块 18×18 的实心区域。
                let (hit, response) =
                    ui.allocate_exact_size(Vec2::splat(18.0), Sense::click());
                let tri = egui::pos2(hit.center().x, hit.center().y);
                // 箭头跟着进度转，不在两态之间硬切 —— 硬切的话动画走到一半会跳一下。
                let t = open_t;
                let color = if response.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    theme::TEXT
                } else {
                    theme::TEXT_WEAK
                };
                ui.painter().add(egui::Shape::convex_polygon(
                    group_tri_points(tri, t),
                    color,
                    Stroke::NONE,
                ));
                response.clicked()
            });
            if row.inner {
                out.toggle_body = true;
            }
            // 正文按进度长出来：裁剪框一路往下扩，文字本身不动。
            //
            // 和分组展开是同一种手感（见 `group_card` 里那段 `set_clip_rect`）：
            // 高度是连续给的，所以中间任意一帧都是「露出一半」，不会一顿一顿。
            // 先按全文量一遍高度，才能算出这一刻该占多高 —— 布局要的是最终尺寸，
            // 不能让下面那排链接按钮跟着文字逐帧重排。
            if open_t > 0.0 {
                let room = ui.available_width();
                let full = ui.painter().layout(
                    body.clone(),
                    FontId::proportional(11.5),
                    theme::TEXT_WEAK,
                    room,
                );
                let full_h = full.size().y.min(BODY_MAX_H);
                let (slot, _) = ui.allocate_exact_size(
                    Vec2::new(room, full_h * open_t),
                    Sense::hover(),
                );
                let clip = ui.clip_rect().intersect(slot);
                // 子区域按**全文**的高度开，只把裁剪框收到这一刻的高度上；
                // 直接按 `slot` 开会让它以为地方只有这么点，正文自己在里面滚。
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(egui::Rect::from_min_size(
                            slot.min,
                            Vec2::new(room, full_h),
                        ))
                        .layout(egui::Layout::top_down(egui::Align::Min)),
                );
                child.set_clip_rect(clip);
                // 摊开之后仍然限高：有的项目把整个更新日志都塞在正文里。
                egui::ScrollArea::vertical()
                    .id_salt("res-detail-body")
                    .max_height(BODY_MAX_H)
                    .auto_shrink([false, true])
                    .show(&mut child, |ui| {
                        ui.label(RichText::new(&body).size(11.5).color(theme::TEXT_WEAK));
                    });
            }
        } else if !body.trim().is_empty() {
            // 一行就说得完：收起来就是全文，箭头点下去什么都不会变，
            // 干脆不画，直接当正文显示。
            ui.add_space(8.0);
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
            ui.add_space(8.0);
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
/// 返回玩家在这一排里改出来的存档名（数据包专用；别的类别恒为 `None`）。
fn detail_filters(
    ui: &mut egui::Ui,
    view: &mut DetailView,
    target: &Option<String>,
    world: &Option<String>,
    worlds: &[String],
    kind: ProjectKind,
    releases: &[crate::versions::Entry],
) -> Option<String> {
    let mut picked_world: Option<String> = None;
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
                .unwrap_or_else(|| "（还没有存档）".to_string());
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

        // 整合包不会装进任何现有实例，说「装进 X」是在骗人。
        if let Some(t) = target.as_ref().filter(|_| kind.installs_into_instance()) {
            ui.add_space(6.0);
            let where_to = match world.as_ref().filter(|_| kind.installs_into_world()) {
                Some(w) => format!("装进 {} / {}", t, w),
                None => format!("装进 {}", t),
            };
            ui.label(
                RichText::new(where_to)
                    .size(11.0)
                    .color(theme::TEXT_FAINT),
            );
        }
    });
    picked_world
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
/// 比换页（0.18）稍慢一点：这里长出来的是一整块版本行，太快会像闪了一下。
const GROUP_ANIM_SECS: f32 = 0.20;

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
/// 上沿永远跟着卡片的 10 走（减掉那 1 像素的内缩，是 9）。下沿要看展开没展开：
/// **收起时表头自己就是卡片的下边缘**，这时候再给方角，指针一放上去就会从
/// 卡片的两道圆角里探出两个直角 —— 还没点下去就先看见卡片像裂了。
/// 展开时下沿接着版本行，方角是对的（不然中间会凹进去一块）。
fn head_hover_corners(open: bool) -> CornerRadius {
    if open {
        CornerRadius {
            nw: 9,
            ne: 9,
            sw: 0,
            se: 0,
        }
    } else {
        CornerRadius::same(9)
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
        .rect_filled(rect, CornerRadius::same(10), theme::card_fill());
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(10),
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
    if response.hovered() {
        // 只亮表头那一块：整张卡片跟着高亮会让人分不清点的是表头还是某一行。
        // 圆角跟着「这一帧还看得见身子吗」走，不是跟着 `open`：
        // 收起的路上身子还没缩完，这时圆角已经切回方形，就会又露出两个直角。
        ui.painter().rect_filled(
            head_rect.shrink(1.0),
            head_hover_corners(open_t > 0.0),
            theme::BG_BOTTOM,
        );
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
    ui.painter().rect_filled(rect, CornerRadius::same(9), fill);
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
    if hover.is_some() {
        let fill = if response.hovered() {
            theme::CARD_HOVER
        } else {
            theme::card_fill()
        };
        ui.painter().rect_filled(rect, CornerRadius::same(10), fill);
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(10),
            Stroke::new(1.0, border),
            StrokeKind::Inside,
        );
    } else if response.hovered() {
        // 分组里的行：整张卡片已经铺好了白底，这里只把指针下那一行点亮。
        ui.painter()
            .rect_filled(rect, CornerRadius::same(8), theme::CARD_HOVER);
        if marks.matched_game.is_some() {
            ui.painter().rect_stroke(
                rect,
                CornerRadius::same(8),
                Stroke::new(1.0, border),
                StrokeKind::Inside,
            );
        }
    } else if marks.matched_game.is_some() {
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(8),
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
    let hovered = button_resp.hovered() && enabled;
    let fill = if !enabled {
        theme::BORDER
    } else if hovered {
        theme::accent_strong()
    } else {
        theme::accent_fill()
    };
    ui.painter()
        .rect_filled(button_rect, CornerRadius::same(6), fill);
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
    if hovered {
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
fn same_mod(a: &str, b: &str) -> bool {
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
    if response.hovered() {
        // 悬停才铺底色：一排一模一样的浅色条子会把卡片压得很重。
        ui.painter()
            .rect_filled(rect, CornerRadius::same(8), theme::CARD_HOVER);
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
                .corner_radius(CornerRadius::same(5))
                .paint_at(ui, icon_rect);
        }
        None => {
            ui.painter().rect_filled(
                icon_rect,
                CornerRadius::same(5),
                theme::BG_BOTTOM,
            );
            ui.painter().rect_stroke(
                icon_rect,
                CornerRadius::same(5),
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
            "实例里已经有".to_string(),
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
    let fill = if response.hovered() {
        theme::CARD_HOVER
    } else {
        theme::card_fill()
    };
    ui.painter().rect_filled(rect, CornerRadius::same(10), fill);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(10),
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
                .rect_filled(chip_rect, CornerRadius::same(5), style.fill);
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

/// 版本号从新到旧排：`1.21.1` 要排在 `1.9.4` 前面。
///
/// 两份下拉（官方正式版、本机装过的）用的是同一套排法，改一处就够了。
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

/// 版本号排序用的键：`1.21.1` 要比 `1.9.4` 大。
fn version_key(text: &str) -> Vec<u32> {
    text.split(['.', '-', '_'])
        .map(|part| part.parse::<u32>().unwrap_or(0))
        .collect()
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
        let shut = head_hover_corners(false);
        assert_eq!(shut.nw, 9);
        assert_eq!(shut.ne, 9);
        assert_eq!(shut.sw, 9, "收起时左下角必须是圆的");
        assert_eq!(shut.se, 9, "收起时右下角必须是圆的");

        // 展开时下沿接着版本行，方角才对 —— 圆角会在中间凹出一块。
        let shown = head_hover_corners(true);
        assert_eq!((shown.nw, shown.ne), (9, 9));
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
}
