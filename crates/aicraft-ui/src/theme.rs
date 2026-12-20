//! 配色与公共绘制件。
//!
//! 拆成单独模块，是为了让 `main.rs` 继续只管状态和流程：长什么样都收在这里，
//! 改配色时不用在几百行界面代码里翻颜色值。
//!
//! 现在的方向是「亮色 + 柔和层次」：近白的背景、白卡片、极细描边与一层
//! 很轻的投影撑出层次感，强调色仍是那抹薄荷绿，但放在亮底上要更深一点
//! （`accent_strong()`）才够清晰。

use egui::layers::ShapeIdx;
use egui::text::{CCursor, CCursorRange, CharIndex};
use egui::text_edit::TextEditState;
use egui::{
    Align2, Color32, CornerRadius, CursorIcon, FontId, Frame, Id, Margin, Painter, Pos2, Rect,
    Response, RichText, Sense, Shape, Stroke, StrokeKind, TextStyle, Ui, Vec2,
};
use std::hash::Hash;
use std::sync::atomic::{AtomicUsize, Ordering};

// ---- 色板 ----
/// 面板底色（顶栏、侧栏、标题栏）
pub const PANEL: Color32 = Color32::from_rgb(0xFF, 0xFF, 0xFF);
/// 中央区域的底色
pub const BG_BOTTOM: Color32 = Color32::from_rgb(0xED, 0xF1, 0xF7);

/// 界面各块底色的不透明度（只在摆了背景图时起作用）。
///
/// 放全局原子量而不是每帧从 Settings 传下来：底色被几十处调用，全都加一个
/// 参数会让每个 `theme::card()` 的调用点都变长，而这四个数只影响「白底
/// 透不透」，没有别的语义。
static ALPHA_CHROME: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(
    aicraft_core::settings::DEFAULT_ALPHA_CHROME,
);
static ALPHA_BACKGROUND: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(
    aicraft_core::settings::DEFAULT_ALPHA_BACKGROUND,
);
static ALPHA_CARD: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(
    aicraft_core::settings::DEFAULT_ALPHA_CARD,
);

/// 现在有没有背景图。
static WALLPAPER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 顶栏要不要透出背景图。
///
/// 跟 [`WALLPAPER`] 分开存：有图不等于要透 —— 玩家可能只想让侧栏和卡片透，
/// 顶栏留着实心当门面。默认关，跟加这个开关之前一模一样。
static TITLEBAR_TRANSPARENT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// 透明顶栏允许透到的最淡一档（约 59%）。
///
/// 这个数是按对比度反推出来的，不是看着定的：顶栏透明后字用 [`TEXT`]，
/// 而 TEXT 压在最暗的壁纸（纯黑）上时，只有这层白够厚，合成出来的底色
/// 才还能让 TEXT 过 4.5:1。再淡一点，深色壁纸下标题就糊了。
/// 见 `the_translucent_title_bar_stays_readable_on_any_wallpaper`。
pub const TITLEBAR_MIN_ALPHA: u8 = 150;

/// 有没有背景图（决定各大块底色要不要让出一点透明度）。
pub fn wallpaper_active() -> bool {
    WALLPAPER.load(Ordering::Relaxed)
}

/// 换背景图之后调一次：没图就把底色还原成不透明。
pub fn set_wallpaper(active: bool) {
    WALLPAPER.store(active, Ordering::Relaxed);
}

/// 顶栏要不要透明。启动时和个性化页拨开关时各调一次。
pub fn set_transparent_titlebar(on: bool) {
    TITLEBAR_TRANSPARENT.store(on, Ordering::Relaxed);
}

/// 顶栏现在是不是透明的。
pub fn titlebar_transparent() -> bool {
    TITLEBAR_TRANSPARENT.load(Ordering::Relaxed)
}

/// 界面的过渡动画开不开（个性化页那个「界面切换时播放过渡动画」）。
///
/// 和 [`set_alphas`] 同一种做法：这类「全局拨一下、几十处控件都跟着变」的偏好
/// 不该一路加参数传下去。控件层只关心结果，不管这个偏好存在哪。默认开。
static ANIMATIONS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// 开 / 关过渡动画。启动时、个性化页拨开关、恢复默认设置各调一次。
pub fn set_animations(on: bool) {
    ANIMATIONS.store(on, Ordering::Relaxed);
}

/// 过渡动画现在开不开。
///
/// 关掉之后各控件要「直接就位」：不是把时长缩到 0，而是干脆别问动画管理器要值，
/// 否则这一帧还会停在半路上。
pub fn animations_on() -> bool {
    ANIMATIONS.load(Ordering::Relaxed)
}

/// 灌入三块不透明度。启动时和设置页拖动时各调一次。
///
/// 取值就是 0..=255 全程：0 全透明、255 完全不透明，中间任意一档都合法。
pub fn set_alphas(alphas: aicraft_core::settings::UiAlphas) {
    ALPHA_CHROME.store(alphas.chrome, Ordering::Relaxed);
    ALPHA_BACKGROUND.store(alphas.background, Ordering::Relaxed);
    ALPHA_CARD.store(alphas.card, Ordering::Relaxed);
}

/// 顶栏底色：主题色，且**永远不透明**。
///
/// 它跟侧栏不再共用那根滑杆了。侧栏是半透明的、让壁纸从底下透上来；
/// 顶栏反过来压成实心主题色，等于给窗口围了一圈框 —— 上面那一行是
/// 系统的门面（标题、账号、最小化、关闭），透出底下的图反而看不清。
///
/// 也正因为不透明，写在它上面的字不能再用 `TEXT*` 那套深灰：
/// 用 [`ink_on_accent`]（压在主题色上的那个颜色）。
///
/// 玩家在「个性化」里勾了透明标题栏的话，这里换成跟侧栏一模一样的
/// 半透明白 —— 同一根滑杆（`alpha_chrome`）、同一个 [`PANEL`] 底，
/// 只是封底在 [`TITLEBAR_MIN_ALPHA`]，免得窗口按钮没地方落脚。
///
/// 没背景图时一律实心：底下没有图可透，半透明只会让顶栏和窗口外的
/// 桌面糊在一起。
pub fn panel_titlebar() -> Color32 {
    if !titlebar_shows_wallpaper() {
        return accent_fill();
    }
    let alpha = ALPHA_CHROME.load(Ordering::Relaxed).max(TITLEBAR_MIN_ALPHA);
    with_alpha(PANEL, alpha)
}

/// 顶栏现在是不是「白底透壁纸」那副样子。
fn titlebar_shows_wallpaper() -> bool {
    wallpaper_active() && titlebar_transparent()
}

/// 写在顶栏上的字该用什么颜色。
///
/// 实心主题色时是 [`ink_on_accent`]（按对比度现挑的那支）；换成半透明白
/// 之后底下是壁纸，白字就不一定看得清了 —— 这时退回正文色 `TEXT`，
/// 压在那一层白雾上，深浅壁纸都还站得住。
pub fn titlebar_ink() -> Color32 {
    if titlebar_shows_wallpaper() {
        TEXT
    } else {
        ink_on_accent()
    }
}

/// 侧栏（导航栏、账户页左栏、管理页左栏）底色，跟顶栏同一档。
pub fn panel() -> Color32 {
    wallpaper_tint(PANEL, ALPHA_CHROME.load(Ordering::Relaxed))
}

/// 中央区域底色，用法同 panel。
pub fn bg_bottom() -> Color32 {
    wallpaper_tint(BG_BOTTOM, ALPHA_BACKGROUND.load(Ordering::Relaxed))
}

/// 卡片底色。
///
/// 跟 `CARD` 的区别就在透明度：卡片上要写字，默认给足 255，
/// 想看清底图时再自己往下拉。
pub fn card_fill() -> Color32 {
    wallpaper_tint(CARD, ALPHA_CARD.load(Ordering::Relaxed))
}

/// 玻璃块最多能有多实。
///
/// 超过这个数就不叫「玻璃」了：底下那张图是玩家自己挑的，
/// 盖成一块死白等于白装了这个功能。
const GLASS_MAX_ALPHA: u8 = 150;

/// 把一个底色做成「玻璃」：跟着卡片滑杆的透明度走，但封顶在 [`GLASS_MAX_ALPHA`]。
///
/// 首页那几个浮在壁纸上的小控件（版本卡片、三条杠按钮）都走这一份，
/// 免得各自写一个透明度、看着不像同一套东西。
fn glass_tint(color: Color32) -> Color32 {
    // 没壁纸时也回不透明：透出来的是页面底色，一块半透明的白压在浅灰蓝上
    // 只会显出一层脏灰，和旁边那些不透明白卡片并排放着像两种材质。
    wallpaper_tint(
        color,
        ALPHA_CARD.load(Ordering::Relaxed).min(GLASS_MAX_ALPHA),
    )
}

/// 「玻璃」卡片的底色。
///
/// 跟着卡片滑杆往下走、但不会比 [`GLASS_MAX_ALPHA`] 更实——玩家把卡片调回
/// 不透明时，首页这块面板也不该突然变成一块死白。
pub fn glass_fill() -> Color32 {
    glass_tint(CARD)
}

/// 有大块底色要画的公共判据：没背景图时一律不透明。
///
/// 滑杆上的值照样留着——玩家清掉背景再换一张，那份手感不用重调一遍；
/// 但没图可透的时候界面必须和没有这套功能时一模一样。
fn wallpaper_tint(color: Color32, alpha: u8) -> Color32 {
    if wallpaper_active() {
        with_alpha(color, alpha)
    } else {
        color
    }
}

/// 中央区域底色，但透明度再乘一个系数（滚动区两头的渐隐用）。
///
/// 渐隐本身就要把底色慢慢淡掉，叠加在「半透明底」上才不会露出底板的白边。
pub fn bg_bottom_faded(scale: f32) -> Color32 {
    let base = bg_bottom();
    with_alpha(base, (base.a() as f32 * scale.clamp(0.0, 1.0)) as u8)
}

/// 把一个不透明色换个 alpha。Color32 是预乘的，直接改字段会显得发灰，
/// 所以绕一圈走线性色。
fn with_alpha(color: Color32, alpha: u8) -> Color32 {
    let [r, g, b, _] = color.to_array();
    Color32::from_rgba_unmultiplied(r, g, b, alpha)
}

/// 两个颜色按 `t` 掺在一起：`t` 为 0 取 `a`，为 1 取 `b`。
///
/// 开关的沟槽要跟着圆点一起换色，而项目里原本没有颜色插值。`Color32` 是预乘的，
/// 直接按通道加权会发灰，所以先拆成原色算完再绕回 `from_rgba_unmultiplied`。
/// 这里两个入参都是实心色，alpha 一并给满。
fn mix_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let [ar, ag, ab, _] = a.to_array();
    let [br, bg, bb, _] = b.to_array();
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_unmultiplied(mix(ar, br), mix(ag, bg), mix(ab, bb), 255)
}

// ---- 时长 ----

/// 时长只有三档。
///
/// 以前有 0.16、0.17、0.18、0.20、0.22、0.24、0.26、0.30 八个数，差十几毫秒
/// 人根本分不出来 —— 分不出来就说明不是「各有讲究」，是各调各的。
/// 收成三档之后，「这东西该多快」变成一道选择题，而不是每次重新掂量。
///
/// 三档的分工：快档是手指直接碰到的反馈（悬停、按下）；中档是「有个东西
/// 在变」（下拉、对话框、导航高亮、卡片进场）；慢档是整块内容换掉（换页、
/// 逐行进场）。启动入场 0.9 秒是另一回事，只播一次，不在这三档里。
pub const FAST_SECS: f32 = 0.12;
/// 中档：有个东西在变。
pub const MID_SECS: f32 = 0.20;
/// 慢档：整块内容换掉。
pub const SLOW_SECS: f32 = 0.30;

// 三档得排得开：挨太近的两档人眼分不出来，那还不如只留一档。
// 差 50ms 是「能感觉到不一样」的下限。
const _: () = assert!(FAST_SECS < MID_SECS && MID_SECS < SLOW_SECS);
const _: () = assert!(MID_SECS - FAST_SECS >= 0.05 && SLOW_SECS - MID_SECS >= 0.05);

/// 悬停过渡的时长（秒）。
///
/// 120ms 是「看得见它动了」和「不觉得它在等」之间的那一点：再短就像硬切，
/// 再长指针扫过一排行时，底下的浅色块会拖成一条尾巴。
pub const HOVER_SECS: f32 = FAST_SECS;

/// 悬停/按下的进度：指针压上来时 0 → 1，挪开时 1 → 0。
///
/// 走 [`egui::Context::animate_bool_with_time_and_easing`]，它自己在过渡期间
/// 会叫醒下一帧，调用方不用管重绘。动画关掉时直接给目标值 —— 不是把时长缩到 0，
/// 而是压根不问动画管理器（跟 [`switch`] 同一条规矩）。
///
/// `id` 得跨帧稳定：自绘控件直接用 `response.id.with("hover")` 就够。
///
/// 时长会乘上 `AICRAFT_SLOWMO` —— 120ms 太快，截图脚本抓不到中间帧，
/// 调试时把它放大几十倍就能一帧一帧看颜色怎么爬上去的。
pub fn hover_t(ctx: &egui::Context, id: Id, hot: bool) -> f32 {
    if !animations_on() {
        return if hot { 1.0 } else { 0.0 };
    }
    let secs = HOVER_SECS * slowmo();
    ctx.animate_bool_with_time_and_easing(id, hot, secs, egui::emath::easing::quadratic_out)
}

/// 按悬停进度把底色从 `from` 掺到 `to`。
///
/// 不用「盖一层半透明的悬停色」：卡片底色本来就半透明（摆了壁纸时更明显），
/// 再叠一层半透明的上去，底下透出来的壁纸会跟着变，颜色就飘了。
/// 这里直接在两支实色之间插值，透不透仍由 `from` / `to` 自己决定。
///
/// `from` 全透明时走另一条路：颜色直接用 `to`，只把透明度推上去 ——
/// 否则中间那几帧会先灰一下（透明的通道值是黑的）再亮起来。
pub fn hover_fill(from: Color32, to: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    if t <= 0.0 {
        return from;
    }
    if t >= 1.0 {
        return to;
    }
    if from.a() == 0 {
        let [r, g, b, _] = to.to_srgba_unmultiplied();
        let alpha = (to.a() as f32 * t).round() as u8;
        return Color32::from_rgba_unmultiplied(r, g, b, alpha);
    }
    let [ar, ag, ab, aa] = from.to_srgba_unmultiplied();
    let [br, bg, bb, ba] = to.to_srgba_unmultiplied();
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_unmultiplied(mix(ar, br), mix(ag, bg), mix(ab, bb), mix(aa, ba))
}
/// 卡片底色
pub const CARD: Color32 = Color32::from_rgb(0xFF, 0xFF, 0xFF);
/// 鼠标悬停时的浅色块
pub const CARD_HOVER: Color32 = Color32::from_rgb(0xF3, 0xF6, 0xFA);
/// 描边：比背景深一点点就够
pub const BORDER: Color32 = Color32::from_rgb(0xE2, 0xE8, 0xF0);
// ---- 圆角 ----

/// 圆角只有三档，按「这块东西有多高」来分。
///
/// 以前是各写各的：2、3、4、5、6、7、8、9、10、12、14、16 十二种。单看每一处
/// 都说得通（「比卡片小一点」「跟图标错开」），但一百多处凑在一个界面里，
/// 差别不到两像素的那些就只是「没对齐」，不是「有层次」。
///
/// 分档的界线是高度：二十来像素的小标签用 6，二十六到五十六的控件用 10，
/// 卡片和浮层用 14。这样圆角始终是高度的一小截，不会出现「小胶囊配大圆弧」。
///
/// 例外只有一类：画在图标里头的那几根线（文件夹的壳和页签、进度条、开关轨道、
/// 头像圆圈）。它们不是「一块面的圆角」，是按形状算出来的，留在原地。
pub const RADIUS_CHIP: u8 = 6;
/// 控件档：按钮、输入框、列表行、图标。
pub const RADIUS_CONTROL: u8 = 10;
/// 卡片档：卡片、对话框、浮层、首页玻璃块。
pub const RADIUS_CARD: u8 = 14;

// 三档得真的是「小、中、大」，而且卡片档别大到不像卡片。
// 写成常量断言：改坏了直接编译不过，不用等跑到界面上才发现。
const _: () = assert!(RADIUS_CHIP < RADIUS_CONTROL);
const _: () = assert!(RADIUS_CONTROL < RADIUS_CARD);
const _: () = assert!(RADIUS_CARD <= 16);

/// 卡片圆角。写成一个常量是为了让「跟着卡片剪」的地方能用同一个数：
/// 比如模组信息气泡的糊底要把那一整张卡片从糊图里露出来，露出的形状
/// 就得跟卡片一模一样，差一像素都会在角上看见一小块直角。
pub const CARD_RADIUS: u8 = RADIUS_CARD;
/// 一套强调色：填充、浅底、亮底上可读的深色、以及压在填充上的字色。
#[derive(Clone, Copy)]
pub struct Accent {
    /// 按钮填充、滑杆、选中圆点
    pub base: Color32,
    /// 选中行的浅底
    pub soft: Color32,
    /// 亮底上可读的深色文字
    pub strong: Color32,
    /// 压在 `base` 上写字的颜色（浅色主题色上白字看不清，得转深）
    pub ink: Color32,
}

/// 16 种主题色，顺序与 `aicraft_core::settings::ThemeColor::ALL` 一致。
///
/// 前三个值是手调的，不是从 base 算出来的：白、黄这类浅色按公式推会糊成
/// 一片，深色按公式推又偏灰，所以干脆一张表写死。黄绿那行就是启动器一直
/// 在用的薄荷绿，换主题色功能上线时不能把默认观感改掉；它排在第一格，
/// 和默认选中的那一格对上。
const PALETTE: [(Color32, Color32, Color32, Color32); 16] = [
    // 黄绿（默认，也就是原来的薄荷绿）
    (
        Color32::from_rgb(0x10, 0xB9, 0x81),
        Color32::from_rgb(0xE6, 0xF7, 0xF0),
        Color32::from_rgb(0x04, 0x7E, 0x5A),
        Color32::WHITE,
    ),
    // 白色
    (
        Color32::from_rgb(0xE9, 0xEC, 0xEC),
        Color32::from_rgb(0xE9, 0xED, 0xF2),
        Color32::from_rgb(0x6B, 0x73, 0x7E),
        Color32::from_rgb(0x2B, 0x31, 0x3A),
    ),
    // 橙色
    (
        Color32::from_rgb(0xF9, 0x80, 0x1D),
        Color32::from_rgb(0xFE, 0xF0, 0xE5),
        Color32::from_rgb(0xA1, 0x5D, 0x29),
        Color32::WHITE,
    ),
    // 品红
    (
        Color32::from_rgb(0xC7, 0x4E, 0xBD),
        Color32::from_rgb(0xF9, 0xEB, 0xF7),
        Color32::from_rgb(0x83, 0x3F, 0x89),
        Color32::WHITE,
    ),
    // 淡蓝
    (
        Color32::from_rgb(0x3A, 0xB3, 0xDA),
        Color32::from_rgb(0xE8, 0xF6, 0xFB),
        Color32::from_rgb(0x2F, 0x7C, 0x9A),
        Color32::WHITE,
    ),
    // 黄色
    (
        Color32::from_rgb(0xFE, 0xD8, 0x3D),
        Color32::from_rgb(0xEF, 0xE8, 0xC1),
        Color32::from_rgb(0x73, 0x6C, 0x3C),
        Color32::from_rgb(0x3A, 0x30, 0x10),
    ),
    // 粉红
    (
        Color32::from_rgb(0xF3, 0x8B, 0xAA),
        Color32::from_rgb(0xFE, 0xF2, 0xF5),
        Color32::from_rgb(0x9E, 0x64, 0x7E),
        Color32::from_rgb(0x3B, 0x1E, 0x28),
    ),
    // 灰色
    (
        Color32::from_rgb(0x47, 0x4F, 0x52),
        Color32::from_rgb(0xEA, 0xEB, 0xEB),
        Color32::from_rgb(0x37, 0x40, 0x49),
        Color32::WHITE,
    ),
    // 淡灰
    (
        Color32::from_rgb(0x9D, 0x9D, 0x97),
        Color32::from_rgb(0xF4, 0xF4, 0xF3),
        Color32::from_rgb(0x6A, 0x6F, 0x72),
        Color32::WHITE,
    ),
    // 青色
    (
        Color32::from_rgb(0x16, 0x9C, 0x9C),
        Color32::from_rgb(0xE4, 0xF4, 0xF4),
        Color32::from_rgb(0x19, 0x6E, 0x75),
        Color32::WHITE,
    ),
    // 紫色
    (
        Color32::from_rgb(0x89, 0x32, 0xB8),
        Color32::from_rgb(0xF1, 0xE7, 0xF7),
        Color32::from_rgb(0x5E, 0x2E, 0x86),
        Color32::WHITE,
    ),
    // 蓝色
    (
        Color32::from_rgb(0x3C, 0x44, 0xAA),
        Color32::from_rgb(0xE9, 0xE9, 0xF5),
        Color32::from_rgb(0x30, 0x39, 0x7E),
        Color32::WHITE,
    ),
    // 棕色
    (
        Color32::from_rgb(0x83, 0x54, 0x32),
        Color32::from_rgb(0xF1, 0xEB, 0xE7),
        Color32::from_rgb(0x5B, 0x43, 0x36),
        Color32::WHITE,
    ),
    // 绿色
    (
        Color32::from_rgb(0x5E, 0x7C, 0x16),
        Color32::from_rgb(0xEC, 0xF0, 0xE4),
        Color32::from_rgb(0x44, 0x5B, 0x25),
        Color32::WHITE,
    ),
    // 红色
    (
        Color32::from_rgb(0xB0, 0x2E, 0x26),
        Color32::from_rgb(0xF6, 0xE7, 0xE6),
        Color32::from_rgb(0x76, 0x2C, 0x2E),
        Color32::WHITE,
    ),
    // 黑色
    (
        Color32::from_rgb(0x1D, 0x1D, 0x21),
        Color32::from_rgb(0xE5, 0xE5, 0xE5),
        Color32::from_rgb(0x1D, 0x22, 0x2B),
        Color32::WHITE,
    ),
];

/// 当前生效的主题色下标。界面只在主线程跑，用 Relaxed 就够。
static ACTIVE_THEME: AtomicUsize = AtomicUsize::new(0);

fn accent_index(color: aicraft_core::settings::ThemeColor) -> usize {
    use aicraft_core::settings::ThemeColor;
    // 下标必须和 `PALETTE` 的行序对齐；黄绿是默认色，排在 0。
    match color {
        ThemeColor::Lime => 0,
        ThemeColor::White => 1,
        ThemeColor::Orange => 2,
        ThemeColor::Magenta => 3,
        ThemeColor::LightBlue => 4,
        ThemeColor::Yellow => 5,
        ThemeColor::Pink => 6,
        ThemeColor::Gray => 7,
        ThemeColor::LightGray => 8,
        ThemeColor::Cyan => 9,
        ThemeColor::Purple => 10,
        ThemeColor::Blue => 11,
        ThemeColor::Brown => 12,
        ThemeColor::Green => 13,
        ThemeColor::Red => 14,
        ThemeColor::Black => 15,
    }
}

/// 某个主题色的完整配色（画色板预览时也要用）。
pub fn accent_of(color: aicraft_core::settings::ThemeColor) -> Accent {
    let (base, soft, strong, ink) = PALETTE[accent_index(color)];
    Accent {
        base,
        soft,
        strong,
        ink,
    }
}

/// 当前主题色。
pub fn accent() -> Accent {
    let (base, soft, strong, ink) = PALETTE[ACTIVE_THEME.load(Ordering::Relaxed)];
    Accent {
        base,
        soft,
        strong,
        ink,
    }
}

/// 强调色（按钮填充）
pub fn accent_fill() -> Color32 {
    accent().base
}

/// 强调色的浅底（选中行、选中背景）
pub fn accent_soft() -> Color32 {
    accent().soft
}

/// 亮底上可读的强调色文字
pub fn accent_strong() -> Color32 {
    accent().strong
}

/// 压在强调色填充上写字的颜色（调色板里手定的那个）。
pub fn accent_ink() -> Color32 {
    accent().ink
}

/// 一段颜色的相对亮度（WCAG 定义）。
fn relative_luminance(color: Color32) -> f32 {
    let [r, g, b, _] = color.to_array();
    let channel = |v: u8| {
        let v = v as f32 / 255.0;
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
}

/// 两色之间的 WCAG 对比度（1:1 到 21:1）。
///
/// 只给用例和 [`ink_on_accent`] 的判据用；界面不直接调它。
fn contrast_ratio(a: Color32, b: Color32) -> f32 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// 压在 [`accent_fill`] 上最读得清的那支颜色：深色还是白色，按亮度现挑。
///
/// 顶栏现在是实心主题色，而主题色有十六种 —— 写死白色的话，薄荷绿上只有
/// 2.5:1（勉强看一眼就累），黄色上更是 1.4:1（几乎看不见）；写死深色，
/// 换成黑色主题又成了黑底黑字。所以按对比度挑，换什么主题都自动成立。
///
/// 算法就是标准的 WCAG 对比度公式，两个候选各算一遍取大的那个。
/// 三个候选：正文色、纯黑、纯白。
///
/// **必须带上纯黑**：品红那套（`#C74EBD`）亮度正好卡在中间，白只有 4.00:1、
/// 正文色 3.66:1，两个都不够门槛；纯黑却有 5.25:1。只用「深色 / 白色」
/// 两支去挑，这套主题就没有合格解。
pub fn ink_on_accent() -> Color32 {
    let base = accent_fill();
    let candidates = [TEXT, Color32::BLACK, Color32::WHITE];
    candidates
        .into_iter()
        .max_by(|a, b| {
            let ra = contrast_ratio(*a, base);
            let rb = contrast_ratio(*b, base);
            // 平手时优先正文色（比纯黑柔和），其次纯黑。
            ra.partial_cmp(&rb).unwrap_or(std::cmp::Ordering::Equal)
        })
        .unwrap_or(TEXT)
}

/// 主题色的色块。`selected` 时套一圈深色描边并打勾，未选中只有一道浅边。
///
/// 白色、淡灰这些浅色在卡片底色上几乎看不出边界，所以无论选没选中都得
/// 描边，不能只靠填充色区分。
pub fn color_swatch(
    ui: &mut Ui,
    color: aicraft_core::settings::ThemeColor,
    selected: bool,
) -> Response {
    const SIZE: f32 = 30.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(SIZE), Sense::click());
    let accent = accent_of(color);
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), accent.base);
    painter.rect_stroke(
        rect.shrink(0.5),
        CornerRadius::same(RADIUS_CONTROL),
        Stroke::new(1.0, BORDER),
        StrokeKind::Inside,
    );
    if selected {
        painter.rect_stroke(
            rect.shrink(1.5),
            CornerRadius::same(RADIUS_CONTROL),
            Stroke::new(2.0, accent.strong),
            StrokeKind::Inside,
        );
        let c = rect.center();
        let path = vec![
            Pos2::new(c.x - 5.0, c.y + 0.2),
            Pos2::new(c.x - 1.6, c.y + 3.6),
            Pos2::new(c.x + 5.2, c.y - 3.6),
        ];
        painter.add(Shape::line(path, Stroke::new(2.0, accent.ink)));
    }
    hand(response)
}
/// 正文
pub const TEXT: Color32 = Color32::from_rgb(0x1E, 0x29, 0x3B);
/// 次要文字
pub const TEXT_WEAK: Color32 = Color32::from_rgb(0x6B, 0x7A, 0x8C);
/// 错误
pub const DANGER: Color32 = Color32::from_rgb(0xDC, 0x2F, 0x3C);
/// 警告（琥珀色）
pub const WARN: Color32 = Color32::from_rgb(0xB4, 0x6A, 0x00);
/// 调试、详细两级的弱化文字
pub const TEXT_FAINT: Color32 = Color32::from_rgb(0x93, 0x9F, 0xAE);
/// 细线（日志行之间、版本行之间）：比 `BORDER` 再淡一档，
/// 一天要出现十来条，和描边同浓度会抢正文的视线。
pub const RULE: Color32 = Color32::from_rgb(0xE8, 0xED, 0xF4);
/// 警告标签的浅底：琥珀字压在这个底上才读得清。
pub const WARN_TINT: Color32 = Color32::from_rgb(0xFD, 0xF3, 0xE3);
/// 危险动作图标键的悬停浅底：红字压上去要够淡，整列才不会一片警报色。
pub const DANGER_TINT: Color32 = Color32::from_rgb(0xFD, 0xEC, 0xEE);
/// 空轨道的底（内存条、滑杆槽）：比 `BORDER` 略深一点，
/// 才压得住上面那一段实色。
pub const TRACK: Color32 = Color32::from_rgb(0xE7, 0xED, 0xF5);

/// 日志等级对应的颜色：错误红、警告琥珀、信息正文、调试/详细灰。
pub fn level_color(level: aicraft_core::logging::Level) -> Color32 {
    use aicraft_core::logging::Level;
    match level {
        Level::Error => DANGER,
        Level::Warn => WARN,
        Level::Info => TEXT,
        Level::Debug => TEXT_WEAK,
        Level::Trace => TEXT_FAINT,
    }
}

/// 把整套配色与间距装进 egui 的全局样式。
///
/// 主题色变了要再调一次：强调色在 `visuals()` 里落地（悬停、选中、按下
/// 都吃这几项），只改全局变量不动样式的话，按钮还是旧颜色。
pub fn install(ctx: &egui::Context, color: aicraft_core::settings::ThemeColor) {
    ACTIVE_THEME.store(accent_index(color), Ordering::Relaxed);
    // 0.37 起样式按主题分开存，得先声明「一直用亮色」
    ctx.set_theme(egui::ThemePreference::Light);
    let mut style = (*ctx.style_of(egui::Theme::Light)).clone();
    style.visuals = visuals();

    style.spacing.item_spacing = Vec2::new(9.0, 9.0);
    style.spacing.button_padding = Vec2::new(13.0, 6.0);
    style.spacing.interact_size.y = 28.0;
    // 滚动条默认向外展开（见 `scroll_outside`）：egui 的浮动条子拿内容右沿
    // 当基准往左长，这里把基准整体外推一整条加两像素呼吸，悬停加宽时条子
    // 长进右侧留白，不压住内容。浮层与嵌套列表各自在 `ScrollArea` 前把
    // `bar_outer_margin` 归零，保持内展。
    style.spacing.scroll.bar_outer_margin = -(style.spacing.scroll.bar_width + 2.0);

    // 关掉「标签文字可选中」。
    //
    // egui 默认开着它，于是每一个 `ui.label(..)` 都变成能拖选的文本区域：
    // 鼠标一移上去就变成 I 形光标，看着像整页都能编辑。启动器的字是界面，
    // 不是文档 —— 玩家不会来这里复制版本号，只会觉得光标很怪。
    // 真要复制的地方（日志、路径）用的是 `TextEdit`，不受这个开关影响。
    style.interaction.selectable_labels = false;

    style.text_styles = [
        (
            egui::TextStyle::Heading,
            FontId::new(19.0, egui::FontFamily::Proportional),
        ),
        (
            egui::TextStyle::Body,
            FontId::new(13.5, egui::FontFamily::Proportional),
        ),
        (
            egui::TextStyle::Button,
            FontId::new(13.5, egui::FontFamily::Proportional),
        ),
        (
            egui::TextStyle::Small,
            FontId::new(11.0, egui::FontFamily::Proportional),
        ),
        (
            egui::TextStyle::Monospace,
            FontId::new(12.0, egui::FontFamily::Monospace),
        ),
    ]
    .into_iter()
    .collect();

    ctx.set_style_of(egui::Theme::Light, style);
}

/// 亮色主题的完整视觉参数。
fn visuals() -> egui::Visuals {
    let mut v = egui::Visuals::light();
    v.dark_mode = false;

    v.override_text_color = Some(TEXT);
    v.weak_text_color = Some(TEXT_WEAK);
    v.panel_fill = PANEL;
    v.window_fill = CARD;
    v.window_stroke = Stroke::new(1.0, BORDER);
    v.window_corner_radius = CornerRadius::same(RADIUS_CARD);
    v.window_shadow = egui::epaint::Shadow {
        offset: [0, 10],
        blur: 28,
        spread: 0,
        color: Color32::from_black_alpha(30),
    };
    v.popup_shadow = v.window_shadow;
    // 悬浮提示（tooltip）和下拉菜单在 egui 里共用这一个圆角，没有单独的
    // tooltip 圆角可调：取标签档，提示框看着利落，菜单也跟着收一点。
    v.menu_corner_radius = CornerRadius::same(RADIUS_CHIP);
    // 输入框：比白再浅一点点的灰，一眼能看出「这里能打字」
    v.extreme_bg_color = Color32::from_rgb(0xF5, 0xF8, 0xFC);
    v.text_edit_bg_color = Some(Color32::from_rgb(0xF5, 0xF8, 0xFC));
    v.faint_bg_color = CARD_HOVER;
    v.code_bg_color = Color32::from_rgb(0xF2, 0xF6, 0xFA);
    v.hyperlink_color = accent_strong();
    v.selection.bg_fill = accent_soft();
    v.selection.stroke = Stroke::new(1.0, accent_fill());
    v.striped = false;
    v.button_frame = true;
    // 悬停在可点控件上时给手型。
    //
    // egui 默认是 `None`（跟着原生工具箱的习惯走，按钮不变光标），
    // 结果是：同一个界面上，一部分按钮有手型（各自写了 `on_hover_cursor`），
    // 另一部分没有 —— 看着像有的能点有的不能。
    // 这里是浏览器式的约定，全局统一之后就不用每个按钮各补一句。
    v.interact_cursor = Some(egui::CursorIcon::PointingHand);

    // 不可交互的元素（分隔线、窗口描边等）
    v.widgets.noninteractive.bg_fill = CARD;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    v.widgets.noninteractive.corner_radius = CornerRadius::same(RADIUS_CONTROL);

    // 普通按钮：白底 + 细边
    v.widgets.inactive.weak_bg_fill = Color32::from_rgb(0xFB, 0xFC, 0xFE);
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    v.widgets.inactive.corner_radius = CornerRadius::same(RADIUS_CONTROL);

    // 悬停：底色压灰一点，边框深一点
    v.widgets.hovered.weak_bg_fill = CARD_HOVER;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(0xC3, 0xCF, 0xDE));
    v.widgets.hovered.fg_stroke = Stroke::new(1.0, TEXT);
    v.widgets.hovered.corner_radius = CornerRadius::same(RADIUS_CONTROL);

    // 按下：浅绿 + 绿边
    v.widgets.active.weak_bg_fill = accent_soft();
    v.widgets.active.bg_stroke = Stroke::new(1.0, accent_fill());
    v.widgets.active.fg_stroke = Stroke::new(1.0, accent_strong());
    v.widgets.active.corner_radius = CornerRadius::same(RADIUS_CONTROL);

    v.widgets.open = v.widgets.active;
    v
}

/// 卡片能投下的一层极轻的阴影，用来在近白背景上分出层次。
fn soft_shadow() -> egui::epaint::Shadow {
    egui::epaint::Shadow {
        offset: [0, 2],
        blur: 10,
        spread: 0,
        color: Color32::from_black_alpha(14),
    }
}

/// 一张卡片：圆角、细边、内边距、轻投影。
pub fn card() -> Frame {
    Frame::NONE
        .fill(card_fill())
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(CARD_RADIUS))
        .inner_margin(Margin::symmetric(16, 14))
        .shadow(soft_shadow())
}

/// 在一块给定矩形上画「玻璃」：半透明底 + 细白边 + 轻投影。
///
/// 不用 `Frame` 是因为首页那颗版本胶囊得**先算出宽度**才知道底该画多大：
/// 宽度取决于名字有多长（短名字保证正方形、长名字横向铺开），
/// `Frame` 那条路是「先排内容、再按内容量底」，胶囊反过来。
pub fn paint_glass_panel(painter: &Painter, rect: Rect) {
    let radius = CornerRadius::same(RADIUS_CARD);
    // 投影先画：它比底板大一圈，后画会盖住底板边缘。
    painter.add(
        egui::epaint::Shadow {
            offset: [0, 4],
            blur: 18,
            spread: 0,
            color: Color32::from_black_alpha(10),
        }
        .as_shape(rect, radius),
    );
    painter.rect(
        rect,
        radius,
        glass_fill(),
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(0xFF, 0xFF, 0xFF, 190)),
        StrokeKind::Inside,
    );
}

/// 浅灰内凹块（日志区、设备码展示）
pub fn inset() -> Frame {
    Frame::NONE
        .fill(Color32::from_rgb(0xF6, 0xF9, 0xFC))
        .stroke(Stroke::new(1.0, Color32::from_rgb(0xE6, 0xED, 0xF5)))
        .corner_radius(CornerRadius::same(RADIUS_CONTROL))
        .inner_margin(Margin::symmetric(12, 10))
}

/// 「当前选中」那张卡片：白底不变，描边和投影都换成主题绿。
///
/// 用在目录列表这种「一次只有一个当前项」的地方——扫描一眼就知道
/// 启动器现在认的是哪一行，不用去读那枚「当前」小标签。
pub fn selected_card() -> Frame {
    Frame::NONE
        .fill(card_fill())
        .stroke(Stroke::new(1.0, accent_fill()))
        .corner_radius(CornerRadius::same(CARD_RADIUS))
        .inner_margin(Margin::symmetric(16, 14))
        .shadow(egui::epaint::Shadow {
            offset: [0, 2],
            blur: 12,
            spread: 1,
            // 光晕必须跟着主题色走：描边已经换成新颜色了，光晕还留着薄荷绿的话，
            // 换一次主题色，选中的那张卡就像没对准一样浮着一层旧绿。
            color: with_alpha(accent_fill(), 46),
        })
}

/// 小标签：灰底圆角的一行小字，用来放「主类 / 库数量」这类属性。
/// 一枚标签的配色：底色、描边、文字。
///
/// 默认那套（`chip`）是中性灰，适合「Java 17」「95 个库」这种属性；
/// 需要一眼分辨的标签（比如加载器）用这组自己带颜色。
#[derive(Clone, Copy)]
pub struct ChipStyle {
    pub fill: Color32,
    pub stroke: Color32,
    pub text: Color32,
}

/// 加载器标签的配色：各取自家 logo 的主色，压淡成底、压深成字。
///
/// 用颜色而不是只靠文字，是为了「一眼扫过去就知道哪几个是魔改过的」：
/// 名字各不相同（`1.20.1-Fabric`、`ATM10 To the Sky`、`涟漪之篇·如涟漪之所见`），
/// 靠读字太慢，靠颜色一眼就分得开。
///
/// 原版用草方块的淡绿：MC 里最经典的那块草皮，比纯灰更像「这就是原样的东西」。
pub fn loader_chip(kind: Option<aicraft_core::loader::LoaderKind>) -> ChipStyle {
    use aicraft_core::loader::LoaderKind;
    match kind {
        // 草方块：顶面那种黄绿，底色调到几乎看不出颜色，字用草茎的深绿
        None => ChipStyle {
            fill: Color32::from_rgb(0xEA, 0xF6, 0xE2),
            stroke: Color32::from_rgb(0xCB, 0xE4, 0xBB),
            text: Color32::from_rgb(0x4E, 0x7B, 0x33),
        },
        // Fabric 的 logo 是米色方块，整体偏暖的卡其
        Some(LoaderKind::Fabric) => ChipStyle {
            fill: Color32::from_rgb(0xF7, 0xF1, 0xDF),
            stroke: Color32::from_rgb(0xE2, 0xD4, 0xB2),
            text: Color32::from_rgb(0x7A, 0x63, 0x33),
        },
        // Forge 的 logo 是一块铸铁砧：几乎不带色相的淡灰。
        //
        // 第一版给了一点蓝（`#46566E` 的藏青字 + 淡蓝底），本意是「铁器反光」，
        // 但和界面上那些冷蓝的属性标签太像，一列排下来分不清谁是谁。
        // 现在压成纯灰，只靠明暗说话 —— 灰是这一页里唯一「没有颜色」的那个，
        // 反而最好认。
        Some(LoaderKind::Forge) => ChipStyle {
            fill: Color32::from_rgb(0xF0, 0xF1, 0xF3),
            stroke: Color32::from_rgb(0xD5, 0xD8, 0xDD),
            text: Color32::from_rgb(0x56, 0x5C, 0x64),
        },
        // NeoForge 是狐狸火，但火苗的中间那层是橙不是红。
        //
        // 上一版取的是焰心外侧最浓的那圈（`#B4440E`），在亮底上读起来偏砖红，
        // 和「删除版本」那枚危险色挨得太近。现在往橙挪一档，饱和度也降下来：
        // 它应该像个和气的橘色徽章，不是警告。
        Some(LoaderKind::NeoForge) => ChipStyle {
            fill: Color32::from_rgb(0xFF, 0xF3, 0xE3),
            stroke: Color32::from_rgb(0xF7, 0xD4, 0xAC),
            text: Color32::from_rgb(0xB9, 0x6A, 0x1C),
        },
    }
}

/// 四枚加载器徽记的位图，编译期塞进 exe。
///
/// 用的是各家官方的 64×64 图（经 HMCL 仓库转存），比自绘的矢量形状更像
/// 玩家在别处见过的那个标志。四张合计 16 KB，且只有第一次画到时才解码。
static GRASS_PNG: &[u8] = include_bytes!("../assets/loader-grass.png");
static FABRIC_PNG: &[u8] = include_bytes!("../assets/loader-fabric.png");
static FORGE_PNG: &[u8] = include_bytes!("../assets/loader-forge.png");
static NEOFORGE_PNG: &[u8] = include_bytes!("../assets/loader-neoforge.png");

/// 上传到显存之后的一组句柄，按 `egui::Context` 缓存一次。
struct LoaderTextures {
    grass: egui::TextureHandle,
    fabric: egui::TextureHandle,
    forge: egui::TextureHandle,
    neoforge: egui::TextureHandle,
}

impl LoaderTextures {
    fn load(ctx: &egui::Context) -> Self {
        // 解码失败时给一张 1×1 的透明图，画出来是空的但不炸——四张图都是
        // 编译期嵌进来的，正常路径上不会走到这儿。
        let blank = || {
            ctx.load_texture(
                "loader-blank",
                egui::ColorImage::new([1, 1], vec![Color32::TRANSPARENT]),
                egui::TextureOptions::LINEAR,
            )
        };
        let one = |name: &str, bytes: &[u8]| match aicraft_core::png::decode(bytes) {
            Ok(img) => {
                let (chunks, _) = img.rgba.as_chunks::<4>();
                let pixels: Vec<Color32> = chunks
                    .iter()
                    .map(|c| Color32::from_rgba_unmultiplied(c[0], c[1], c[2], c[3]))
                    .collect();
                ctx.load_texture(
                    name,
                    egui::ColorImage::new([img.width, img.height], pixels),
                    egui::TextureOptions::LINEAR,
                )
            }
            Err(_) => blank(),
        };
        Self {
            grass: one("loader-grass", GRASS_PNG),
            fabric: one("loader-fabric", FABRIC_PNG),
            forge: one("loader-forge", FORGE_PNG),
            neoforge: one("loader-neoforge", NEOFORGE_PNG),
        }
    }

    fn get(&self, kind: Option<aicraft_core::loader::LoaderKind>) -> &egui::TextureHandle {
        use aicraft_core::loader::LoaderKind;
        match kind {
            None => &self.grass,
            Some(LoaderKind::Fabric) => &self.fabric,
            Some(LoaderKind::Forge) => &self.forge,
            Some(LoaderKind::NeoForge) => &self.neoforge,
        }
    }
}

fn loader_textures(ctx: &egui::Context) -> std::sync::Arc<LoaderTextures> {
    let id = egui::Id::unique("aicraft-loader-textures");
    if let Some(cached) = ctx.data(|d| d.get_temp::<std::sync::Arc<LoaderTextures>>(id)) {
        return cached;
    }
    let fresh = std::sync::Arc::new(LoaderTextures::load(ctx));
    ctx.data_mut(|d| d.insert_temp(id, fresh.clone()));
    fresh
}

/// 加载器的小徽记：官方 64×64 位图缩到目标尺寸。
///
/// 纹理按 `egui::Context` 缓存（`loader_textures`），每帧只是重画同一个
/// `TextureId`，不会反复解码或上传。
pub fn loader_glyph(ui: &Ui, rect: Rect, kind: Option<aicraft_core::loader::LoaderKind>) {
    let textures = loader_textures(ui.ctx());
    let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    ui.painter()
        .image(textures.get(kind).id(), rect, uv, Color32::WHITE);
}

/// 代理端（Velocity）的徽记：一个点分出两条路。
///
/// 没有官方彩色 logo 可用（Velocity 仓库里没有位图），而它跟原版共用草方块
/// 会让人以为这是个能直接开的服——所以画一个「转发」的图形：左一个点，
/// 右侧分成上下两条，末端各一个点。
pub fn proxy_glyph(ui: &Ui, rect: Rect) {
    let painter = ui.painter();
    let color = accent_strong();
    let radius = rect.width().min(rect.height()) * 0.09;
    let left = Pos2::new(rect.left() + rect.width() * 0.28, rect.center().y);
    let mid_x = rect.left() + rect.width() * 0.52;
    let right_x = rect.left() + rect.width() * 0.76;
    let top = Pos2::new(right_x, rect.center().y - rect.height() * 0.22);
    let bottom = Pos2::new(right_x, rect.center().y + rect.height() * 0.22);
    let stroke = Stroke::new(rect.width() * 0.055, color);
    painter.line_segment([left, Pos2::new(mid_x, rect.center().y)], stroke);
    painter.line_segment([Pos2::new(mid_x, rect.center().y), top], stroke);
    painter.line_segment([Pos2::new(mid_x, rect.center().y), bottom], stroke);
    for point in [left, top, bottom] {
        painter.circle_filled(point, radius, color);
    }
}

/// 带徽记的标签：左边一枚 12px 图标，右边是字，其余和 [`chip`] 一样。
pub fn chip_loader(
    ui: &mut Ui,
    kind: Option<aicraft_core::loader::LoaderKind>,
    text: &str,
) -> Response {
    let style = loader_chip(kind);
    let font = FontId::new(11.5, egui::FontFamily::Proportional);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font, style.text);
    // 图标 12 + 间隔 5 + 字 + 左右内边距
    let size = Vec2::new(galley.size().x + 12.0 + 5.0 + 16.0, galley.size().y + 7.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(RADIUS_CHIP), style.fill);
    painter.rect_stroke(
        rect,
        CornerRadius::same(RADIUS_CHIP),
        Stroke::new(1.0, style.stroke),
        StrokeKind::Inside,
    );
    let icon_size = 12.0;
    let icon_rect = Rect::from_center_size(
        Pos2::new(rect.left() + 8.0 + icon_size / 2.0, rect.center().y),
        Vec2::splat(icon_size),
    );
    loader_glyph(ui, icon_rect, kind);
    painter.galley(
        Pos2::new(
            icon_rect.right() + 5.0,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        style.text,
    );
    response
}

/// 只有字的加载器标签：配色仍按加载器分，但不画徽记。
///
/// 资源下载页一行底排常常要并排三四个标签，每个都带一枚 8px 图标时，
/// 图标比字还抢眼，读起来像一排小印章。那里只留文字，颜色照样能把
/// Fabric / Forge / NeoForge 分开。
pub fn chip_loader_plain(ui: &mut Ui, kind: Option<aicraft_core::loader::LoaderKind>, text: &str) {
    let style = loader_chip(kind);
    let font = FontId::new(11.5, egui::FontFamily::Proportional);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font, style.text);
    let size = galley.size() + Vec2::new(16.0, 7.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(RADIUS_CHIP), style.fill);
    painter.rect_stroke(
        rect,
        CornerRadius::same(RADIUS_CHIP),
        Stroke::new(1.0, style.stroke),
        StrokeKind::Inside,
    );
    painter.galley(rect.center() - galley.size() / 2.0, galley, style.text);
}

/// 向导里选加载器的那一排按钮：图标 + 名字，选中时浅绿底、绿边、深绿字。
///
/// 用自绘而不是 `selectable_label`，是因为后者只画字——四个选项排在一起时
/// 「Fabric / Forge / NeoForge」三个词头两个字母完全一样，扫一眼分不出来，
/// 有图标就在读字之前先把它们分开了。
pub fn loader_pick(
    ui: &mut Ui,
    kind: Option<aicraft_core::loader::LoaderKind>,
    picked: bool,
) -> Response {
    let text = match kind {
        Some(k) => k.label(),
        None => "原版",
    };
    let font = FontId::new(12.5, egui::FontFamily::Proportional);
    let color = if picked { accent_strong() } else { TEXT };
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, color);
    let icon_size = 14.0;
    let size = Vec2::new(
        icon_size + 6.0 + galley.size().x + 22.0,
        galley.size().y.max(icon_size) + 12.0,
    );
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());

    // 悬停底色 120ms 淡进来；选中态一步到位，不跟着指针走。
    let hot = hover_t(ui.ctx(), response.id.with("hover"), response.hovered());
    let fill = if picked {
        accent_soft()
    } else {
        hover_fill(Color32::TRANSPARENT, CARD_HOVER, hot)
    };
    if fill != Color32::TRANSPARENT {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), fill);
    }
    if picked {
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(RADIUS_CONTROL),
            Stroke::new(1.0, accent_fill()),
            StrokeKind::Inside,
        );
    }
    let icon_rect = Rect::from_center_size(
        Pos2::new(rect.left() + 11.0 + icon_size / 2.0, rect.center().y),
        Vec2::splat(icon_size),
    );
    loader_glyph(ui, icon_rect, kind);
    ui.painter().galley(
        Pos2::new(
            icon_rect.right() + 6.0,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        color,
    );
    hand(response)
}

/// 单选圆点。HMCL 那种「自动 / 手动」二选一用的就是它。
///
/// 不直接用 `ui.radio_value`：egui 的圆点在浅色主题下是灰圈 + 灰点，
/// 选中态不够明确。这里自己画：16px 圆环，选中的填主题绿并留一圈白芯，
/// 未选中的只有一道 1.4px 的灰边。
pub fn radio(ui: &mut Ui, selected: bool, text: &str) -> Response {
    let font = FontId::new(12.5, egui::FontFamily::Proportional);
    let galley = ui.painter().layout_no_wrap(
        text.to_owned(),
        font,
        if selected { TEXT } else { TEXT_WEAK },
    );
    let size = Vec2::new(
        DOT + 9.0 + galley.size().x,
        (DOT + 8.0).max(galley.size().y + 8.0),
    );
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let painter = ui.painter();
    let center = egui::Pos2::new(rect.left() + DOT / 2.0, rect.center().y);
    if selected {
        painter.circle_filled(center, DOT / 2.0, accent_fill());
        painter.circle_filled(center, DOT / 2.0 - 3.4, Color32::WHITE);
    } else {
        painter.circle_stroke(
            center,
            DOT / 2.0 - 0.7,
            Stroke::new(1.4, Color32::from_rgb(0xC3, 0xD0, 0xDE)),
        );
    }
    let text_pos = egui::Pos2::new(
        rect.left() + DOT + 9.0,
        rect.center().y - galley.size().y / 2.0,
    );
    painter.galley(text_pos, galley, if selected { TEXT } else { TEXT_WEAK });
    hand(response)
}

/// 单选圆点的直径。
const DOT: f32 = 15.0;

/// 一条横向滑块。返回值是「玩家动了没有」，值在 `value` 里。
///
/// 自己画而不直接用 `egui::Slider`：那个控件会带一串数字和可拖动的标签，
/// 我们要的是「细轨 + 一个圆钮」，数字放到右边的输入框里去。
/// `value` 是 0.0..=1.0 的比例，由调用方换算成 MiB。
pub fn slider(ui: &mut Ui, value: &mut f32, enabled: bool) -> Response {
    let width = ui.available_width().max(60.0);
    let (rect, mut response) =
        ui.allocate_exact_size(Vec2::new(width, TRACK_H + 14.0), Sense::click_and_drag());
    if !enabled {
        response = response.on_disabled_hover_text("自动分配模式下无法手动调节");
    }
    let track =
        egui::Rect::from_center_size(rect.center(), Vec2::new(rect.width() - KNOB, TRACK_H));
    let painter = ui.painter();
    let line = if enabled {
        Stroke::new(TRACK_H, Color32::from_rgb(0xDD, 0xE5, 0xEF))
    } else {
        Stroke::new(TRACK_H, Color32::from_rgb(0xEC, 0xF0, 0xF5))
    };
    painter.hline(track.x_range(), track.center().y, line);

    let ratio = value.clamp(0.0, 1.0);
    let fill_right = track.left() + track.width() * ratio;
    if enabled && ratio > 0.0 {
        painter.hline(
            track.left()..=fill_right,
            track.center().y,
            Stroke::new(TRACK_H, accent_fill()),
        );
    }
    let knob = egui::Pos2::new(fill_right, track.center().y);
    let knob_color = if enabled {
        accent_fill()
    } else {
        Color32::from_rgb(0xC8, 0xD3, 0xE0)
    };
    painter.circle_filled(knob, KNOB / 2.0, knob_color);

    if enabled && (response.dragged() || response.clicked())
        && let Some(pos) = response.interact_pointer_pos() {
        let next = ((pos.x - track.left()) / track.width()).clamp(0.0, 1.0);
        if (next - *value).abs() > f32::EPSILON {
            *value = next;
            response.mark_changed();
        }
    }
    if enabled {
        response = hand(response);
    }
    response
}

/// 滑块轨道厚度与圆钮直径。
const TRACK_H: f32 = 4.0;
const KNOB: f32 = 15.0;

/// 「名字 + 滑杆 + 靠右的读数」一整行。
///
/// 滑杆会一直撑到右边那列数字的左沿，读数则贴着卡片右沿右对齐——
/// 这样上下几行的轨道起点、终点都落在同一根竖线上，读数也是。
/// 读数由 `text` 现算，所以拖动的那一帧数字就跟着变。
pub fn slider_row(ui: &mut Ui, label: &str, ratio: &mut f32, text: impl Fn(f32) -> String) -> bool {
    // 名字和读数各占一列定宽，字是画进去的：普通 label 会按字宽收缩，
    // 于是「侧边栏」那行的轨道就比「顶部标题栏」那行多伸出去一截。
    const LABEL_W: f32 = 78.0;
    const PERCENT_W: f32 = 30.0;
    const GAP: f32 = 4.0;
    const ROW_H: f32 = 24.0;
    let font = FontId::new(12.0, egui::FontFamily::Proportional);
    let small = FontId::new(11.0, egui::FontFamily::Proportional);
    // 宽度按整行预算算死，别拿「当前还剩多少」去凑：横排里多伸出去一点，
    // 父级可用宽度就跟着变宽，下一行的轨道于是又长一截，几行会参差不齐。
    // 用整行开始时的可用宽度：横排里头它会一路缩水，下一行就短一截。
    let full_w = ui.available_width();
    let slider_w = (full_w - LABEL_W - PERCENT_W - GAP * 2.0).max(80.0);
    let mut changed = false;
    ui.horizontal(|ui| {
        // 横排默认会给每个控件之间塞一点间距；这里三块的宽度是算好的，
        // 再叠上间距就会超出可用宽度，把父级撑宽，下一行跟着变长。
        ui.spacing_mut().item_spacing.x = 0.0;
        let (name_rect, _) = ui.allocate_exact_size(Vec2::new(LABEL_W, ROW_H), Sense::hover());
        ui.painter().text(
            name_rect.left_center(),
            Align2::LEFT_CENTER,
            label,
            font,
            TEXT_WEAK,
        );
        ui.add_space(GAP);
        let drag = ui
            .allocate_ui_with_layout(
                Vec2::new(slider_w, ROW_H),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| slider(ui, ratio, true),
            )
            .inner;
        changed = drag.changed();
        ui.add_space(GAP);
        let (pct_rect, _) = ui.allocate_exact_size(Vec2::new(PERCENT_W, ROW_H), Sense::hover());
        ui.painter().text(
            pct_rect.right_center(),
            Align2::RIGHT_CENTER,
            text(*ratio),
            small,
            TEXT_WEAK,
        );
    });
    changed
}

pub fn chip(ui: &mut Ui, text: &str) {
    let font = FontId::new(11.5, egui::FontFamily::Proportional);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font, TEXT_WEAK);
    let size = galley.size() + Vec2::new(16.0, 7.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        CornerRadius::same(RADIUS_CHIP),
        Color32::from_rgb(0xF1, 0xF5, 0xF9),
    );
    painter.rect_stroke(
        rect,
        CornerRadius::same(RADIUS_CHIP),
        Stroke::new(1.0, Color32::from_rgb(0xE6, 0xEC, 0xF4)),
        StrokeKind::Inside,
    );
    let pos = rect.center() - galley.size() / 2.0;
    painter.galley(pos, galley, TEXT_WEAK);
}

/// 版本列表的一整行：整行可点，选中时浅绿底 + 左侧一道竖线。
///
/// 右边原来还印着一枚「Java 17」：那是启动时才用得上的信息，一列排下来
/// 每行都缀一个，眼睛反而先去读它。它的用处只有启动那一下，不必逐行读。
///
/// `loader` 是挂的加载器（`None` = 纯原版）。它同时决定行首那枚 30px 的
/// 版本图标 —— 一列排下来，哪几个是 Fabric、哪个是 Forge，看形状就分开了，
/// 不必逐行读名字。名字右边只留一小截加载器名做补充（图标认不出时的兜底）。
///
/// 每一行自己就是一张白卡片：圆角 + 细边，浮在浅灰蓝的页面底上。
/// 选中时描边换成主题绿、底色转成浅绿，跟目录列表里那张「当前」卡片同一套语言。
///
/// `reserve_right` 是右端留给浮动图标键的宽度：行里的字（尤其是那枚加载器
/// 标签）不许爬到图标底下。图标本身不在这里画 —— 它们得注册在这一行之后，
/// 命中时才压得住整行，否则点齿轮会连着把这一行也选中。
pub fn version_item(
    ui: &mut Ui,
    name: &str,
    loader: Option<aicraft_core::loader::LoaderKind>,
    selected: bool,
    reserve_right: f32,
) -> Response {
    // 30px 图标塞进 44px 的行里会显得顶格，行高提到 52 才有呼吸感。
    let height = 52.0;
    let (slot, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::click());
    // 行与行之间留一点缝，卡片才不会连成一片。
    let rect = slot.shrink2(Vec2::new(0.0, 1.5));

    let hot = hover_t(ui.ctx(), response.id.with("hover"), response.hovered());
    let fill = if selected {
        accent_soft()
    } else {
        hover_fill(CARD, CARD_HOVER, hot)
    };
    ui.painter()
        .rect_filled(rect, CornerRadius::same(CARD_RADIUS), fill);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(CARD_RADIUS),
        Stroke::new(1.0, if selected { accent_fill() } else { BORDER }),
        StrokeKind::Inside,
    );

    let text_color = if selected { accent_strong() } else { TEXT };
    let inner = rect.shrink2(Vec2::new(14.0, 0.0));
    // 行首的版本图标：按加载器选图，比名字先被看见。
    const ICON: f32 = 30.0;
    let icon_rect = Rect::from_center_size(
        Pos2::new(inner.left() + ICON / 2.0, inner.center().y),
        Vec2::splat(ICON),
    );
    loader_glyph(ui, icon_rect, loader);
    let name_left = icon_rect.right() + 12.0;
    let name_font = FontId::new(13.5, egui::FontFamily::Proportional);
    // 先量一下名字多宽，标签才知道该从哪儿起 —— 版本名长短差别很大
    // （`1.20.1` 和 `涟漪之篇·如涟漪之所见` 能差十倍），写死偏移会错位。
    let name_width = ui
        .painter()
        .layout_no_wrap(name.to_owned(), name_font.clone(), text_color)
        .size()
        .x;
    ui.painter().text(
        Pos2::new(name_left, inner.center().y),
        Align2::LEFT_CENTER,
        name,
        name_font,
        text_color,
    );

    {
        // 名字右边补一枚小标签：行首那个大图标说「它是谁」，这枚说
        // 「它叫什么」——图标认不准的时候，还是得有一行字能读。
        // 标签里不再放 10px 图标，一行两个同样的图标只会看着重复。
        let label = loader.map(|kind| kind.label()).unwrap_or("原版");
        let style = loader_chip(loader);
        let galley = ui.painter().layout_no_wrap(
            label.to_owned(),
            FontId::new(10.5, egui::FontFamily::Proportional),
            style.text,
        );
        let chip_size = galley.size() + Vec2::new(16.0, 3.0);
        let left = name_left + name_width + 8.0;
        // 名字太长时会把这一行撑满，那就干脆不画标签：
        // 宁可少一枚标签，也不要让文字顶到卡片边上。
        let right_limit = inner.right() - 14.0 - reserve_right;
        if left + chip_size.x <= right_limit {
            let chip_rect = Rect::from_min_size(
                Pos2::new(left, inner.center().y - chip_size.y / 2.0),
                chip_size,
            );
            let painter = ui.painter();
            painter.rect_filled(chip_rect, CornerRadius::same(RADIUS_CHIP), style.fill);
            painter.rect_stroke(
                chip_rect,
                CornerRadius::same(RADIUS_CHIP),
                Stroke::new(1.0, style.stroke),
                StrokeKind::Inside,
            );
            painter.galley(
                Pos2::new(
                    chip_rect.center().x - galley.size().x / 2.0,
                    chip_rect.center().y - galley.size().y / 2.0,
                ),
                galley,
                style.text,
            );
        }
    }

    if selected {
        let bar = egui::Rect::from_min_size(
            Pos2::new(rect.left() + 3.0, rect.top() + 14.0),
            Vec2::new(3.0, height - 28.0),
        );
        ui.painter().rect_filled(bar, CornerRadius::same(2), accent_fill());
    }

    response
}

/// 主按钮：绿底白字。用来标出「这里的下一步就是它」。
/// 弹窗统一用的底板：白底、细描边、圆角 12、18×16 的内边距。
///
/// 内边距不能省：`egui::Modal` 的默认框几乎没有留白，文字会贴着边，
/// 看着像被裁掉了。向导和几个确认框共用这一份，免得各写一套又各不相同。
pub fn dialog_frame() -> Frame {
    Frame::NONE
        .fill(CARD)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(12.0)
        .inner_margin(Margin::symmetric(18, 16))
}

/// 弹窗里的按钮高度：几个确认框的按钮要一样高，不然并排看着会歪。
pub const DIALOG_BUTTON_HEIGHT: f32 = 34.0;

/// 画一个「定尺寸 + 文字居中」的按钮。
///
/// 为什么要包一层布局：`Button::min_size` 只是把按钮**撑大**，按钮里的文字
/// 是按**外层 Ui 的对齐方式**摆的。左边那种默认左对齐的横排里，多出来的宽度
/// 全堆在文字右边 —— 看着就是「保存」两个字缩在左上角。这里先给按钮一块
/// 精确大小的地，再用「居中且撑满」的布局放进去，文字自然落在正中间。
fn fixed_button(ui: &mut Ui, button: egui::Button<'_>, enabled: bool, size: Vec2) -> Response {
    ui.allocate_ui_with_layout(
        size,
        egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
        |ui| ui.add_enabled(enabled, button),
    )
    .inner
}

/// 弹窗里的主按钮（确认类动作）。宽度由调用方给，好让并排的按钮等宽。
pub fn dialog_primary_button(ui: &mut Ui, text: &str, enabled: bool, min_width: f32) -> Response {
    let button = egui::Button::new(RichText::new(text).size(13.5).strong().color(accent_ink()))
        .fill(accent_fill())
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(RADIUS_CONTROL));
    fixed_button(
        ui,
        button,
        enabled,
        Vec2::new(min_width, DIALOG_BUTTON_HEIGHT),
    )
}

/// 弹窗里的次要按钮（取消 / 次操作）。
pub fn dialog_button(ui: &mut Ui, text: &str, enabled: bool, min_width: f32) -> Response {
    let button = egui::Button::new(RichText::new(text).size(13.5).color(TEXT))
        .fill(CARD)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(RADIUS_CONTROL));
    fixed_button(
        ui,
        button,
        enabled,
        Vec2::new(min_width, DIALOG_BUTTON_HEIGHT),
    )
}

/// 白底、悬停变绿的一枚按钮。
///
/// 底色得随悬停变，而 `egui::Button::fill` 是固定值（`fill` 一旦给了就覆盖
/// 样式表里那套 hover/active 配色），所以只能自己画：先 `allocate` 占位，
/// 再按 `response.hovered()` 挑底色，最后把文字居中画上去。
///
/// 悬停时底色是 `accent_fill()`、字转白——和主按钮一个观感，玩家一眼知道「点这里是往下走」。
pub fn hover_green_button(ui: &mut Ui, text: &str, enabled: bool, min_width: f32) -> Response {
    let height = DIALOG_BUTTON_HEIGHT;
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(min_width, height),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );

    let hot = hover_t(
        ui.ctx(),
        response.id.with("hover"),
        enabled && response.hovered(),
    );
    let (fill, stroke, ink) = if !enabled {
        (CARD, Stroke::new(1.0, BORDER), TEXT_FAINT)
    } else if hot > 0.0 {
        (
            hover_fill(CARD, accent_fill(), hot),
            Stroke::NONE,
            accent_ink(),
        )
    } else {
        (CARD, Stroke::new(1.0, BORDER), TEXT)
    };

    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), fill);
    if stroke != Stroke::NONE {
        painter.rect_stroke(
            rect,
            CornerRadius::same(RADIUS_CONTROL),
            stroke,
            StrokeKind::Inside,
        );
    }
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::new(13.5, egui::FontFamily::Proportional),
        ink,
    );

    if enabled {
        hand(response)
    } else {
        response
    }
}

/// 工具栏里的一枚小主按钮：和同一行的输入框、下拉框一样高，宽度由调用方给。
///
/// 高度取 `interact_size.y`（全局 28）而不是写死：这一行里并排着 `TextEdit`
/// 和下拉框，两者都是 28 高，按钮高出一截整行就会参差；写死 28 又会在
/// 玩家把界面缩放调大之后比邻居矮一截。
///
/// 底色是主题色实心 —— 它和「下载」那枚是同一种「点这里就往下走」的键，
/// 用同一种涂法，玩家不用重新认。
pub fn small_primary_button(ui: &mut Ui, text: &str, enabled: bool, min_width: f32) -> Response {
    let height = ui.spacing().interact_size.y.max(28.0);
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(min_width, height),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );

    let hot = hover_t(
        ui.ctx(),
        response.id.with("hover"),
        enabled && (response.hovered() || response.is_pointer_button_down_on()),
    );
    let fill = if !enabled {
        BORDER
    } else {
        hover_fill(accent_fill(), accent_strong(), hot)
    };
    ui.painter()
        .rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), fill);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::new(13.0, egui::FontFamily::Proportional),
        if enabled { accent_ink() } else { TEXT_FAINT },
    );

    if enabled {
        hand(response)
    } else {
        response
    }
}

/// 和 [`small_primary_button`] 同一副骨架，只是白底：同一行里并排时一样高、
/// 一样粗、一样的圆角，只有底色和字色不同。
///
/// 白底键放的是一行里「次要的那个动作」。一行里两三个实心彩键，玩家得逐个读字
/// 才知道该点哪个；留一个彩的就够了，其余的退回白底描边，主次一眼分得开。
///
/// 描边用 `BORDER` 而不是加深底色：这一行本身贴在白卡片上，纯白底不描边会
/// 和卡片融成一片，看不出是可点的。
pub fn small_ghost_button(ui: &mut Ui, text: &str, enabled: bool, min_width: f32) -> Response {
    let height = ui.spacing().interact_size.y.max(28.0);
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(min_width, height),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );

    let hot = hover_t(
        ui.ctx(),
        response.id.with("hover"),
        enabled && (response.hovered() || response.is_pointer_button_down_on()),
    );
    // 悬停时只轻轻压一层灰：白底键不是这一行的主角，浮起来太抢眼反而把
    // 视线从彩键上拽走。
    let fill = hover_fill(CARD, Color32::from_rgb(0xF1, 0xF5, 0xFA), hot);
    ui.painter()
        .rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), fill);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(RADIUS_CONTROL),
        Stroke::new(1.0, hover_fill(BORDER, TEXT_FAINT, hot)),
        egui::StrokeKind::Inside,
    );
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::new(13.0, egui::FontFamily::Proportional),
        if enabled { TEXT } else { TEXT_FAINT },
    );

    if enabled {
        hand(response)
    } else {
        response
    }
}

/// 和 [`small_ghost_button`] 同一副骨架，字与描边换成警示色：删除这类不可逆的
/// 动作跟别的按钮排在一列时，既不该退回 egui 默认小按钮（高度、圆角都对不上），
/// 也不该用实心红——实心会把旁边的彩键压下去，而它一年也点不到一次。
pub fn small_danger_button(ui: &mut Ui, text: &str, enabled: bool, min_width: f32) -> Response {
    let height = ui.spacing().interact_size.y.max(28.0);
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(min_width, height),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );

    let hot = hover_t(
        ui.ctx(),
        response.id.with("hover"),
        enabled && (response.hovered() || response.is_pointer_button_down_on()),
    );
    // 平时只是一颗描边加浅红字的键，和普通白底键同一分量；悬停才让红浮上来。
    let fill = hover_fill(CARD, DANGER_TINT, hot);
    ui.painter()
        .rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), fill);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(RADIUS_CONTROL),
        Stroke::new(1.0, hover_fill(BORDER, DANGER, hot)),
        egui::StrokeKind::Inside,
    );
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::new(13.0, egui::FontFamily::Proportional),
        if enabled { DANGER } else { TEXT_FAINT },
    );

    if enabled {
        hand(response)
    } else {
        response
    }
}

/// 弹窗里的破坏性按钮（确认删除）：红字红边，底还是白的，不抢主按钮的色。
pub fn dialog_danger_button(ui: &mut Ui, text: &str, enabled: bool, min_width: f32) -> Response {
    let button = egui::Button::new(RichText::new(text).size(13.5).strong().color(DANGER))
        .fill(CARD)
        .stroke(Stroke::new(1.0, DANGER))
        .corner_radius(CornerRadius::same(RADIUS_CONTROL));
    fixed_button(
        ui,
        button,
        enabled,
        Vec2::new(min_width, DIALOG_BUTTON_HEIGHT),
    )
}

/// 一个确认框要说的话。
///
/// 五个确认框（删版本、删账号、删文件、恢复默认、补全缺失）原来各写一遍
/// `Modal::new(...).frame(dialog_frame())` + 标题 + 一行说明 + 取消/确认两颗键，
/// 除了文案与宽度之外一模一样。抄到第六个的时候就会开始走样 —— 有的按钮 92 宽、
/// 有的 108，有的标题后面忘了留那 6 像素。统一收到这里，调用方只说「问什么」。
pub struct Confirm<'a> {
    /// 弹窗自己的 Id。每处必须不同：同一帧里两个同名 Modal 会互相抢焦点。
    pub id: &'a str,
    /// 第一行，问句。
    pub title: &'a str,
    /// 问句下面加粗的那一行：版本名、账号名这类「你要动的是这一个」。
    /// 没有具体对象时给 `None`（比如「恢复默认设置」）。
    pub subject: Option<&'a str>,
    /// 说明文字，一行一条。颜色由 [`Confirm::danger`] 决定。
    pub lines: &'a [&'a str],
    /// 确认键是不是红的（不可逆的删除用红）。
    pub danger: bool,
    /// 正文要不要用警示色。删除类通常要，但「删的只是自己那一层、不碰存档」
    /// 这种半安全的场合该保持中性 —— 语气比按钮更值得细调。
    pub warn: bool,
    /// 确认键上的字。
    pub confirm: &'a str,
    /// 弹窗宽度。默认的几个都是 380，管理页那个文件删除窄一点（370）。
    pub width: f32,
}

/// 确认框里玩家的选择。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// 按了确认键。
    Confirmed,
    /// 按了取消、点了遮罩，或者按了 Esc。
    Dismissed,
    /// 还在等。
    Pending,
}

/// 画一个确认框，把「按了什么」交回去；关掉的状态由调用方自己清。
///
/// 这里只管画和收集按键，不碰任何状态：确认之后要删文件还是改设置，
/// 是调用方的事 —— 弹窗本身不该知道「版本」和「账号」的区别。
pub fn confirm_dialog(ctx: &egui::Context, busy: bool, ask: Confirm<'_>) -> Answer {
    let mut confirmed = false;
    let mut dismissed = false;

    let response = egui::Modal::new(egui::Id::unique(ask.id))
        .frame(dialog_frame())
        .show(ctx, |ui| {
            ui.set_width(ask.width);
            ui.label(RichText::new(ask.title).size(15.0).strong());
            if let Some(subject) = ask.subject {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(subject)
                        .size(12.5)
                        .color(TEXT)
                        .strong(),
                );
            }
            if !ask.lines.is_empty() {
                ui.add_space(6.0);
            }
            let ink = if ask.warn { WARN } else { TEXT_WEAK };
            for line in ask.lines {
                ui.label(RichText::new(*line).size(11.5).color(ink));
            }
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                if dialog_button(ui, "取消", !busy, 92.0).clicked() {
                    dismissed = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let hit = if ask.danger {
                        dialog_danger_button(ui, ask.confirm, !busy, 92.0)
                    } else {
                        dialog_primary_button(ui, ask.confirm, !busy, 108.0)
                    };
                    if hit.clicked() {
                        confirmed = true;
                    }
                });
            });
        });

    if response.should_close() {
        dismissed = true;
    }
    if confirmed {
        Answer::Confirmed
    } else if dismissed {
        Answer::Dismissed
    } else {
        Answer::Pending
    }
}
pub fn primary_button(ui: &mut Ui, text: &str, enabled: bool) -> Response {
    let button = egui::Button::new(RichText::new(text).size(14.0).strong().color(accent_ink()))
        .fill(accent_fill())
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(RADIUS_CONTROL));
    fixed_button(ui, button, enabled, Vec2::new(132.0, 36.0))
}

/// 首页那颗唯一的按钮：大、绿、醒目，一页只有它一个动作。
/// 宽度由调用方给（右下角那块能有多宽就多宽），高度固定 52。
pub fn launch_button(ui: &mut Ui, enabled: bool, width: f32) -> Response {
    let button = egui::Button::new(
        RichText::new("启动游戏")
            .size(17.0)
            .strong()
            .color(accent_ink()),
    )
    .fill(accent_fill())
    .stroke(Stroke::NONE)
    .corner_radius(CornerRadius::same(RADIUS_CARD));
    fixed_button(ui, button, enabled, Vec2::new(width, 52.0))
}

/// 启动弹窗右下角那颗小红按钮。
///
/// 它不再是首页那颗「启动游戏」的替身——位置挪进了卡片里，尺寸也跟着收小，
/// 免得在一张只讲进度的卡片上抢戏。红色还是保留：这是唯一能中断的出口。
pub fn cancel_launch_button(ui: &mut Ui, enabled: bool, text: &str, size: Vec2) -> Response {
    let button = egui::Button::new(
        RichText::new(text)
            .size(13.0)
            .strong()
            .color(Color32::WHITE),
    )
    .fill(DANGER)
    .stroke(Stroke::NONE)
    .corner_radius(CornerRadius::same(RADIUS_CONTROL));
    fixed_button(ui, button, enabled, size)
}

/// 首页那颗按钮旁边的小按钮：一个方角、三条横线，点开/悬停时把版本列表叫出来。
///
/// 尺寸和 `launch_button` 一样高（52），并排放在一起才不显高低。
/// `active` 是「菜单正开着」，这时底色与线条都提亮一档，让人知道列表是从这儿出来的。
pub fn menu_button(ui: &mut Ui, active: bool) -> Response {
    let size = Vec2::new(52.0, 52.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());

    // 悬停 120ms 淡进来；菜单正开着是另一回事，直接给到浅绿。
    let hot = hover_t(ui.ctx(), response.id.with("hover"), response.hovered());
    let lit = active || hot > 0.0;
    // 这颗按钮浮在壁纸上，底色得跟旁边那张版本卡片一样半透明。
    //
    // 悬停/展开时换成主题浅绿，但透明度仍走 `glass_tint`：不然一悬停
    // 就变成一块实心绿，跟卡片不是一套材质了。
    let base = if active {
        accent_soft()
    } else {
        hover_fill(CARD, accent_soft(), hot)
    };
    let fill = glass_tint(base);
    // 描边也跟着透一点，否则边界比底色还实，看着像画了个框。
    let stroke = if active {
        accent_fill()
    } else {
        hover_fill(BORDER, accent_fill(), hot)
    };
    ui.painter().rect(
        rect,
        CornerRadius::same(RADIUS_CONTROL),
        fill,
        Stroke::new(
            1.0,
            with_alpha(stroke, ALPHA_CARD.load(Ordering::Relaxed).min(GLASS_MAX_ALPHA)),
        ),
        StrokeKind::Inside,
    );

    let color = if lit { accent_strong() } else { TEXT_WEAK };
    let line = Stroke::new(1.6, color);
    let c = rect.center();
    let half_w = 8.0;
    for dy in [-5.0_f32, 0.0, 5.0] {
        ui.painter().line_segment(
            [
                Pos2::new(c.x - half_w, c.y + dy),
                Pos2::new(c.x + half_w, c.y + dy),
            ],
            line,
        );
    }

    hand(response)
}

/// 自绘控件收尾用：悬停时给手型光标。
///
/// egui 的 `Button` 会读 `Visuals::interact_cursor`，但我们自己 `allocate_exact_size`
/// 画出来的玩意儿（导航项、图标键、窗口键）不经过 `Button`，一个都不会变手型。
/// 每个都手写一遍 `on_hover_cursor` 容易漏，抽成这一句。
pub fn hand(response: Response) -> Response {
    response.on_hover_cursor(CursorIcon::PointingHand)
}

/// 输入框的右键菜单：剪切 / 复制 / 粘贴 / 全选。
///
/// 用法是「先放控件，再把响应和文本交给它」：
///
/// ```ignore
/// let mut resp = ui.add(egui::TextEdit::singleline(&mut state.query));
/// theme::input_menu(&mut resp, &mut state.query, false);
/// ```
///
/// 剪贴板走系统的（`Cargo.toml` 里给 eframe 开了 `clipboard`），菜单是自己画的，
/// 跟亮色主题一个样子，不弹系统那种灰扑扑的菜单。
///
/// 几个 egui 的坑在这里一次绕掉：
/// - **右键会把选区收掉**。`TextCursorState::pointer_interaction` 只看
///   `pointer.any_pressed()`，不区分左右键，于是右键一按，选中的一段就塌成光标。
///   这里在没按鼠标的帧把选区存一份，右键抬起时塞回去，菜单开着的时候那段字还是亮的。
/// - **复制、剪切不借 egui 的手**。`Event::Copy`/`ViewportCommand::RequestCopy`
///   要求那一帧 `has_focus(id)` 且选区非空，而点菜单按钮本身就会让输入框失焦
///   （`SurrenderFocusOn::Clicks`），再下一帧 `TextEdit` 又会把没焦点时的选区压成光标。
///   所以这里直接读选区、直接 `ctx.copy_text`，剪切再自己删掉那几个字。
/// - **粘贴只能等下一帧**。`ViewportCommand::RequestPaste` 要 eframe 下一帧去问
///   系统剪贴板，再当输入事件送回来；这里负责把焦点还给输入框。
/// - 密码框不给剪切/复制，和 egui 自己的 `copy_if_not_password` 保持一致。
pub fn input_menu(resp: &mut Response, text: &mut String, password: bool) {
    let ctx = resp.ctx.clone();
    let id = resp.id;
    // 选区暂存在 ctx 里，键挂在输入框自己的 Id 下面，不会串到别的框。
    let sel_key = id.with("input-menu-selection");

    if resp.secondary_clicked() {
        // 右键抬起：把按下前的那段选区还回去，菜单里的复制才有东西。
        if let Some(range) = ctx.data_mut(|d| d.remove_temp::<CCursorRange>(sel_key))
            && !range.is_empty()
            && let Some(mut state) = TextEditState::load(&ctx, id)
        {
            state.cursor.set_char_range(Some(range));
            state.store(&ctx, id);
        }
    } else if !ctx.input(|i| i.pointer.any_down()) && ctx.memory(|m| m.has_focus(id)) {
        // 只记「没按键、还拿着焦点」的帧：按住右键的那几帧选区已经塌了，
        // 点完菜单按钮失焦之后的那几帧也一样（`TextEdit` 会把选区压成光标），
        // 记下来都会把好端端的一段字覆盖掉。
        if let Some(state) = TextEditState::load(&ctx, id)
            && let Some(range) = state.cursor.char_range()
        {
            ctx.data_mut(|d| d.insert_temp(sel_key, range));
        }
    }

    let selection = input_menu_selection(&ctx, id, sel_key);
    let can_edit = selection.is_some() && !password;

    let cut = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::X);
    let copy = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::C);
    let paste = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::V);
    let all = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::A);

    let mut edited = false;
    egui::Popup::context_menu(resp)
        .frame(input_menu_frame())
        .width(168.0)
        .show(|ui| {
            ui.set_min_width(152.0);
            ui.spacing_mut().item_spacing.y = 2.0;

            if input_menu_row(ui, "剪切", &ctx.format_shortcut(&cut), can_edit) {
                if let Some(range) = input_menu_selection(&ctx, id, sel_key) {
                    input_menu_cut(&ctx, id, text, range);
                    edited = true;
                }
                ui.close();
            }
            if input_menu_row(ui, "复制", &ctx.format_shortcut(&copy), can_edit) {
                if let Some(range) = input_menu_selection(&ctx, id, sel_key) {
                    ctx.copy_text(range.slice_str(text).to_owned());
                }
                ui.close();
            }
            if input_menu_row(ui, "粘贴", &ctx.format_shortcut(&paste), true) {
                input_menu_command(&ctx, id, egui::ViewportCommand::RequestPaste);
                ui.close();
            }
            ui.add_space(2.0);
            ui.separator();
            ui.add_space(2.0);
            if input_menu_row(ui, "全选", &ctx.format_shortcut(&all), !text.is_empty()) {
                if let Some(mut state) = TextEditState::load(&ctx, id) {
                    state
                        .cursor
                        .set_char_range(Some(CCursorRange::select_all_str(text)));
                    state.store(&ctx, id);
                }
                ctx.memory_mut(|m| m.request_focus(id));
                ui.close();
            }
        });

    if edited {
        resp.mark_changed();
    }
}

/// 现在这段字被选中了多少：优先读输入框自己的状态，读不到再用右键前存的那份。
///
/// 菜单开着的时候点按钮会让输入框失焦，下一帧 `TextEdit` 就把选区压成光标了，
/// 所以「有没有选中」这件事得在两处都看一眼。
fn input_menu_selection(ctx: &egui::Context, id: Id, sel_key: Id) -> Option<CCursorRange> {
    let live = TextEditState::load(ctx, id).and_then(|state| state.cursor.char_range());
    live.filter(|range| !range.is_empty())
        .or_else(|| ctx.data_mut(|d| d.get_temp::<CCursorRange>(sel_key)))
        .filter(|range| !range.is_empty())
}

/// 剪切：选中的那段进系统剪贴板，再从文本里删掉，光标留在原处。
///
/// 不走 egui 的 `Event::Cut`，因为它要求那一帧输入框还有焦点，而点菜单按钮
/// 已经让它失焦了（见 `input_menu` 的注释）。
fn input_menu_cut(ctx: &egui::Context, id: Id, text: &mut String, range: CCursorRange) {
    let chars = range.as_sorted_char_range();
    ctx.copy_text(range.slice_str(text).to_owned());
    let bytes = input_menu_bytes(text, &chars);
    text.replace_range(bytes, "");
    input_menu_caret(ctx, id, chars.start);
    ctx.memory_mut(|m| m.request_focus(id));
}

/// 字符下标换成字节下标：`String::replace_range` 只认字节，中文一个字三个字节。
fn input_menu_bytes(text: &str, chars: &core::ops::Range<CharIndex>) -> core::ops::Range<usize> {
    let at = |index: CharIndex| {
        text.char_indices()
            .nth(index.0)
            .map_or(text.len(), |(byte, _)| byte)
    };
    at(chars.start)..at(chars.end)
}

/// 剪切完把光标放到删掉的位置，免得下一帧还指着一个越界的下标。
fn input_menu_caret(ctx: &egui::Context, id: Id, at: CharIndex) {
    if let Some(mut state) = TextEditState::load(ctx, id) {
        state
            .cursor
            .set_char_range(Some(CCursorRange::one(CCursor::new(at))));
        state.store(ctx, id);
    }
}

/// 右键菜单的一行：整宽、24 高、右边挂快捷键。
fn input_menu_row(ui: &mut Ui, label: &str, shortcut: &str, enabled: bool) -> bool {
    let button = egui::Button::new(RichText::new(label).size(13.0))
        .shortcut_text(RichText::new(shortcut).size(11.0));
    ui.add_enabled_ui(enabled, |ui| {
        ui.add_sized([ui.available_width(), 24.0], button)
    })
    .inner
    .clicked()
}

/// 菜单里的动作都是「先把焦点还回去，再让 egui 下一帧去碰剪贴板」。
fn input_menu_command(ctx: &egui::Context, id: Id, command: egui::ViewportCommand) {
    ctx.memory_mut(|m| m.request_focus(id));
    ctx.send_viewport_cmd(command);
}

/// 右键菜单的框：跟首页那个版本菜单一个调子，只是小一号。
fn input_menu_frame() -> Frame {
    popup_frame()
}

/// 右键小菜单的框：白底、细描边、圆角 8、四周 6px 留白。
///
/// 输入框的右键菜单和皮肤库格子的右键菜单共用这一份 —— 菜单项只有两三个字，
/// 默认的框会窄到只剩文字、左右几乎贴着边。
pub fn popup_frame() -> Frame {
    Frame::NONE
        .fill(CARD)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(RADIUS_CARD))
        .inner_margin(Margin::symmetric(6, 6))
        .shadow(egui::epaint::Shadow {
            offset: [0, 2],
            blur: 10,
            spread: 0,
            color: Color32::from_black_alpha(14),
        })
}

/// 小菜单里的一行：整宽、24 高，能带一点颜色（删除那类用 `DANGER`）。
///
/// 高度写死是因为默认按钮高度跟着字号走，两三个字的菜单项会矮成一排薄片；
/// 宽度取 `available_width`，让每个菜单项左右对齐。
pub fn popup_row(ui: &mut Ui, label: &str, color: Color32) -> bool {
    let mut text = RichText::new(label).size(13.0);
    if color != TEXT {
        text = text.color(color);
    }
    ui.add_sized([ui.available_width(), 24.0], egui::Button::new(text))
        .clicked()
}

/// 标题行里的「刷新」小图标：一段圆弧加个箭头。
///
/// 三个列表页（下载版本 / 目录列表 / 版本列表）的刷新动作都用它，免得各自画一套。
/// 只画图标不写字，省下标题行的横向空间；说明放在悬停提示里。
pub fn refresh_button(ui: &mut Ui, enabled: bool) -> Response {
    // 方框边长对齐标题行里 17pt 文字的行高（egui 约 20px）：
    // 比字高出一截的话，它会把整行顶高，图标看着也偏大。
    refresh_button_sized(ui, enabled, 20.0)
}

/// 同一颗刷新图标，边长由调用方定。
///
/// 标题行里那颗是 20，和 17pt 的字一样高；详情页断连后那块空白里要单独摆
/// 一颗，周围没有字衬着，20 会小得像颗句点。
pub fn refresh_button_sized(ui: &mut Ui, enabled: bool, side: f32) -> Response {
    dial(ui, enabled, side, false)
}

/// 刷新与「恢复默认」共用的那颗环形箭头。
///
/// 两个图标只差旋转方向：刷新顺时针（转一圈重来），恢复默认逆时针（倒退
/// 回去）。除了 `backwards` 这一位，方框、悬停底色、缺口、箭头全都一样，
/// 抄成两份迟早会长歪。
fn dial(ui: &mut Ui, enabled: bool, side: f32, backwards: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(
        Vec2::splat(side),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );

    let hot = hover_t(
        ui.ctx(),
        response.id.with("hover"),
        enabled && response.hovered(),
    );
    let lit = hot > 0.0;
    let fill = hover_fill(Color32::TRANSPARENT, accent_soft(), hot);
    let edge = if lit { accent_fill() } else { BORDER };
    ui.painter().rect(
        rect,
        CornerRadius::same((side * 0.3).round() as u8),
        fill,
        Stroke::new(1.0, edge),
        StrokeKind::Inside,
    );

    let color = if !enabled {
        TEXT_FAINT
    } else if lit {
        accent_strong()
    } else {
        TEXT_WEAK
    };

    // 圆弧留一个缺口，箭头落在缺口那一端，看上去才是「转起来」的意思。
    let c = rect.center();
    let radius = side * 0.24;
    let start = 40.0_f32.to_radians();
    let sweep = 265.0_f32.to_radians();
    let steps = 26_usize;
    // 负号 = 逆时针，和刷新图标方向相反；缺口仍落在同一个角度上。
    let dir = if backwards { -1.0 } else { 1.0 };
    let points: Vec<Pos2> = (0..=steps)
        .map(|i| {
            let a = start + dir * sweep * (i as f32 / steps as f32);
            Pos2::new(c.x + radius * a.cos(), c.y + radius * a.sin())
        })
        .collect();
    ui.painter()
        .add(egui::Shape::line(points, Stroke::new(1.5, color)));

    // 顺时针的切向量是 (-sin, cos)，逆时针是 (sin, -cos)：箭头沿它往前伸。
    let end = start + dir * sweep;
    let (sin, cos) = end.sin_cos();
    let tip_dir = Vec2::new(-sin * dir, cos * dir);
    let radial = Vec2::new(cos, sin);
    let base = Pos2::new(c.x + radius * cos, c.y + radius * sin);
    // 三个尺寸按边长等比缩放，20 时正好是 2.7 / 0.9 / 2.3。
    let k = side / 20.0;
    let tri = vec![
        base + tip_dir * (2.7 * k),
        base - tip_dir * (0.9 * k) + radial * (2.3 * k),
        base - tip_dir * (0.9 * k) - radial * (2.3 * k),
    ];
    ui.painter()
        .add(egui::Shape::convex_polygon(tri, color, Stroke::NONE));

    if enabled {
        hand(response)
    } else {
        response
    }
}

/// 标题行里的「恢复默认」小图标：一个往回拐的箭头。
///
/// 和 [`refresh_button`] 同一套尺寸与配色，放在一起才是一组而不是两个按钮。
/// 区别在箭头方向：刷新是顺时针转回来，恢复默认是**逆时针**倒退回去 ——
/// 图标自己就把「重来一遍」和「退回去」说清了。
pub fn reset_button(ui: &mut Ui, enabled: bool) -> Response {
    dial(ui, enabled, 20.0, true)
}

/// 展开 / 收起用的小箭头。
///
/// 不用「▾ ▴」这类字符：中文字体里经常没有这两个字形，屏幕上会变成一个
/// 空方框。两条线自己画出来，任何机器都一样。
pub fn chevron_button(ui: &mut Ui, open: bool, enabled: bool) -> Response {
    let side = 24.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(side), Sense::click());
    let response = if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    };

    let hot = hover_t(
        ui.ctx(),
        response.id.with("hover"),
        enabled && response.hovered(),
    );
    if hot > 0.0 {
        ui.painter().rect_filled(
            rect,
            6.0,
            hover_fill(Color32::TRANSPARENT, accent_soft(), hot),
        );
    }

    let color = if !enabled {
        TEXT_FAINT
    } else if hot > 0.0 {
        accent_strong()
    } else {
        TEXT_WEAK
    };
    let center = rect.center();
    let half = 3.8;
    let points = if open {
        vec![
            egui::pos2(center.x - half, center.y + half * 0.6),
            egui::pos2(center.x, center.y - half * 0.6),
            egui::pos2(center.x + half, center.y + half * 0.6),
        ]
    } else {
        vec![
            egui::pos2(center.x - half, center.y - half * 0.6),
            egui::pos2(center.x, center.y + half * 0.6),
            egui::pos2(center.x + half, center.y - half * 0.6),
        ]
    };
    ui.painter()
        .add(egui::Shape::line(points, Stroke::new(1.6, color)));
    if enabled {
        hand(response)
    } else {
        response
    }
}

/// 管理页左上角那颗「返回」：一颗左指的小箭头，外面一个圆角框。
///
/// 不写成「‹ 返回」四个字：那一栏内宽只有 154，整串字会一路顶到中轴，
/// 跟居中的标题撞在一起。意思交给悬停提示补。
///
/// 箭头自己画线而不是打「‹」这个字符 —— 中文字体里它的字形偏小偏细，
/// 放进框里像随手点了一下；两条线能画到正好撑满。
pub fn back_button(ui: &mut Ui) -> Response {
    const W: f32 = 30.0;
    const H: f32 = 24.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(W, H), Sense::click());
    let hot = hover_t(ui.ctx(), response.id.with("hover"), response.hovered());

    // 平时白底细边，悬停换成淡绿底 + 深绿边：跟这一栏里别的可点项一个手感。
    let (fill, stroke, ink) = if hot > 0.0 {
        (
            hover_fill(card_fill(), accent_soft(), hot),
            Stroke::new(1.0, accent_strong()),
            accent_strong(),
        )
    } else {
        (card_fill(), Stroke::new(1.0, BORDER), TEXT_WEAK)
    };
    ui.painter().rect(
        rect,
        CornerRadius::same(RADIUS_CONTROL),
        fill,
        stroke,
        StrokeKind::Inside,
    );

    // 「<」：上下一撇各收在中心左侧，尖端朝左。
    let c = rect.center();
    let (reach, half) = (2.7, 4.2);
    let stroke = Stroke::new(1.7, ink);
    ui.painter().line_segment(
        [Pos2::new(c.x + reach, c.y - half), Pos2::new(c.x - reach, c.y)],
        stroke,
    );
    ui.painter().line_segment(
        [Pos2::new(c.x - reach, c.y), Pos2::new(c.x + reach, c.y + half)],
        stroke,
    );

    hand(response)
}


/// 列表行里那几样控件（图标键、开关）统一的高度。
///
/// 这几样东西在一行里并排站着，各自按自己的高度画就会错开一两个像素：
/// 开关的沟槽居中在 26 高的框里，图标键是 24 见方，两个中心就差 1px，
/// 而 1px 在并排的两颗圆角方块上看得出来（玩家报过，见 DEV.md 条目 120）。
/// 所以高度只留这一个常量，两边都从这里取。
pub const ROW_CONTROL_H: f32 = 24.0;

/// 一枚只有图标的方按钮（列表行里「打开 / 删除」那种）。
///
/// 文字按钮在这几行里占掉的宽度很值钱：一行同时有名字、开关、两个操作，
/// 中文两字按钮各占 60 上下，挤得名字没处放。图标 26 见方就够。
///
/// **不带悬停提示**：这三颗键的图形已经说清了「问一句 / 打开 / 丢掉」，
/// 而气泡会跟着鼠标盖在列表上，反而挡住下面那一行。要解释的地方留给
/// 感叹号键里面那个气泡，那才是玩家主动点开才看的信息。
///
/// 图标自己画线，不打字符：文件夹和垃圾桶在中文系统字体里要么缺字形，
/// 要么大小跟旁边的字对不上。
fn icon_button(ui: &mut Ui, enabled: bool, draw: impl FnOnce(&Painter, Pos2, Color32)) -> Response {
    const W: f32 = 26.0;
    const H: f32 = ROW_CONTROL_H;
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(W, H), sense);
    let hot = hover_t(
        ui.ctx(),
        response.id.with("hover"),
        enabled && response.hovered(),
    );
    let (fill, stroke, ink) = if !enabled {
        (card_fill(), Stroke::new(1.0, BORDER), TEXT_FAINT)
    } else if hot > 0.0 {
        (
            hover_fill(card_fill(), accent_soft(), hot),
            Stroke::new(1.0, accent_strong()),
            accent_strong(),
        )
    } else {
        (card_fill(), Stroke::new(1.0, BORDER), TEXT_WEAK)
    };
    ui.painter().rect(
        rect,
        CornerRadius::same(RADIUS_CONTROL),
        fill,
        stroke,
        StrokeKind::Inside,
    );
    draw(ui.painter(), rect.center(), ink);
    hand(response)
}

/// 「打开文件夹」：一个带标签页的文件夹。
pub fn folder_button(ui: &mut Ui, enabled: bool) -> Response {
    icon_button(ui, enabled, |painter, c, ink| {
        let stroke = Stroke::new(1.4, ink);
        let body = Rect::from_min_max(
            Pos2::new(c.x - 6.0, c.y - 3.0),
            Pos2::new(c.x + 6.0, c.y + 5.0),
        );
        painter.rect_stroke(body, CornerRadius::same(2), stroke, StrokeKind::Inside);
        // 标签页：只有左上那一小截，压在文件夹口上。
        let tab = Rect::from_min_max(
            Pos2::new(c.x - 6.0, c.y - 5.0),
            Pos2::new(c.x - 1.5, c.y - 3.0),
        );
        painter.rect_stroke(tab, CornerRadius::same(2), stroke, StrokeKind::Inside);
    })
}

/// 「删除」：一个垃圾桶。盖子单独一条横线，桶身收窄一点。
pub fn trash_button(ui: &mut Ui, enabled: bool) -> Response {
    icon_button(ui, enabled, |painter, c, ink| {
        let stroke = Stroke::new(1.4, ink);
        // 提手
        painter.line_segment(
            [Pos2::new(c.x - 2.0, c.y - 6.0), Pos2::new(c.x + 2.0, c.y - 6.0)],
            stroke,
        );
        // 盖
        painter.line_segment(
            [Pos2::new(c.x - 5.0, c.y - 4.0), Pos2::new(c.x + 5.0, c.y - 4.0)],
            stroke,
        );
        // 桶身：两侧各往里收一点，底边封口
        painter.line_segment(
            [Pos2::new(c.x - 3.5, c.y - 4.0), Pos2::new(c.x - 2.8, c.y + 5.0)],
            stroke,
        );
        painter.line_segment(
            [Pos2::new(c.x + 3.5, c.y - 4.0), Pos2::new(c.x + 2.8, c.y + 5.0)],
            stroke,
        );
        painter.line_segment(
            [Pos2::new(c.x - 2.8, c.y + 5.0), Pos2::new(c.x + 2.8, c.y + 5.0)],
            stroke,
        );
        // 桶里两道竖线：没有它们，远看只是一个杯子。
        painter.line_segment(
            [Pos2::new(c.x - 1.0, c.y - 1.5), Pos2::new(c.x - 0.8, c.y + 3.0)],
            stroke,
        );
        painter.line_segment(
            [Pos2::new(c.x + 1.0, c.y - 1.5), Pos2::new(c.x + 0.8, c.y + 3.0)],
            stroke,
        );
    })
}
/// 「这个模组从哪儿来」：一个圈里一支感叹号。
///
/// 和「打开 / 删除」同款方框，只是图形换成感叹号 —— 一颗字母 i 在这台机器
/// 的中文字体里会和旁边的字对不齐，画线反而稳。
pub fn info_button(ui: &mut Ui, enabled: bool) -> Response {
    icon_button(ui, enabled, |painter, c, ink| {
        painter.circle_stroke(c, 6.0, Stroke::new(1.4, ink));
        // 竖笔短一点、点离得开一点：挨太近远看就是一条线，认不出是感叹号。
        painter.line_segment(
            [Pos2::new(c.x, c.y - 3.4), Pos2::new(c.x, c.y + 0.2)],
            Stroke::new(1.6, ink),
        );
        painter.circle_filled(Pos2::new(c.x, c.y + 3.4), 0.95, ink);
    })
}

/// 「有新版本」：一枚朝上的箭头。
///
/// 跟「打开 / 删除 / 信息」同款方框，只是底色换成强调色 —— 这一颗是列表里
/// 唯一「可以动」的键，混在几枚灰键里也该一眼看见。图形画线不写字：箭头的
/// 字形在不同字体里胖瘦差得远，画出来才和旁边几颗一样重。
pub fn update_button(ui: &mut Ui, enabled: bool) -> Response {
    const W: f32 = 26.0;
    const H: f32 = 24.0;
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(W, H), sense);
    let hot = hover_t(
        ui.ctx(),
        response.id.with("hover"),
        enabled && response.hovered(),
    );
    let (fill, stroke, ink) = if !enabled {
        (card_fill(), Stroke::new(1.0, BORDER), TEXT_FAINT)
    } else if hot > 0.0 {
        (
            hover_fill(accent_soft(), accent_strong(), hot),
            Stroke::new(1.0, accent_strong()),
            accent_ink(),
        )
    } else {
        (accent_soft(), Stroke::new(1.0, accent_strong()), accent_strong())
    };
    ui.painter().rect(
        rect,
        CornerRadius::same(RADIUS_CONTROL),
        fill,
        stroke,
        StrokeKind::Inside,
    );
    let c = rect.center();
    let pen = Stroke::new(1.6, ink);
    // 杆：底下留一点空，看着才像一支箭而不是一根竖线。
    ui.painter().line_segment(
        [Pos2::new(c.x, c.y + 5.5), Pos2::new(c.x, c.y - 3.6)],
        pen,
    );
    // 两撇箭头。收在 4.6 上：再长就顶到方框的圆角上了。
    ui.painter().line_segment(
        [Pos2::new(c.x - 4.0, c.y - 0.2), Pos2::new(c.x, c.y - 4.6)],
        pen,
    );
    ui.painter().line_segment(
        [Pos2::new(c.x + 4.0, c.y - 0.2), Pos2::new(c.x, c.y - 4.6)],
        pen,
    );
    hand(response)
}
/// 一条会跟着展开进度连续翻面的小箭头。
///
/// [`chevron_button`] 只管「开着 / 收着」两态；折叠动画里箭头得一路转过去，
/// 走到一半卡住再跳一下最扎眼。`openness` 0 朝下、1 朝上。
pub fn chevron_glyph(painter: &Painter, center: Pos2, openness: f32, color: Color32) {
    let stroke = Stroke::new(1.4, color);
    let (tip, left, right) = chevron_points(center, openness);
    painter.line_segment([left, tip], stroke);
    painter.line_segment([tip, right], stroke);
}

/// 那条折线箭头的三个点：尖端与左右两端。
///
/// 单独拎出来是为了能测：尖端在中心上方还是下方，直接决定「箭头朝哪儿」，
/// 而这件事只有三个坐标能说清楚，画到画布上再去数像素就太绕了。
fn chevron_points(center: Pos2, openness: f32) -> (Pos2, Pos2, Pos2) {
    let half = 3.6;
    // reach 为正时尖端压在中心下面（箭头朝下），转成负的就翻上去了。
    let reach = half * 0.55 * (1.0 - 2.0 * openness.clamp(0.0, 1.0));
    (
        Pos2::new(center.x, center.y + reach),
        Pos2::new(center.x - half, center.y - reach),
        Pos2::new(center.x + half, center.y - reach),
    )
}

/// 首页版本标题旁边那颗齿轮：点开就是这一份实例的管理页。
///
/// 跟标题栏的窗口按钮同一套手感：平时只是一枚灰图标，悬停才浮出一块淡底。
/// 图形直接复用侧边栏那枚「设置」——同一件事在哪儿都该长同一个样子。
/// 首页那颗齿轮：点开就是这一份实例的管理页。
///
/// 边长由调用方给 —— 两处用法差得不少：
///
/// - 标题旁那颗要 34：标题是 26 号字，齿轮比它小一号才压得住。
/// - 版本胶囊里那颗只放得下 26：它是卡片里的附属动作，占 34 会把整张卡
///   撑成一条长条，胶囊就不方了。
///
/// 图标按边长的七成画，缩到 26 仍认得出是齿轮。
pub fn gear_button_sized(ui: &mut Ui, enabled: bool, side: f32) -> Response {
    let side = side.max(18.0);
    let glyph = side * 0.7;
    // 灰着的时候连点击都不该收：`Sense::click()` 照样会认下这一下，
    // 调用方一个疏忽就跳进了一个「没有版本可管」的管理页。
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(side), sense);
    let response = if enabled {
        response.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        response
    };

    let hot = hover_t(ui.ctx(), response.id.with("hover"), enabled && response.hovered());
    if hot > 0.0 {
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(RADIUS_CONTROL),
            hover_fill(Color32::TRANSPARENT, accent_soft(), hot),
        );
    }

    let color = if !enabled {
        TEXT_FAINT
    } else if hot > 0.0 {
        hover_fill(TEXT_WEAK, accent_strong(), hot)
    } else {
        TEXT_WEAK
    };
    // 上抬 1px 是因为文字的视觉中心在字身中线上方一点，正中对齐看着偏低。
    nav_glyph(
        ui.painter(),
        rect.center() - Vec2::new(0.0, 1.0),
        glyph,
        NavGlyph::Settings,
        color,
    );

    if enabled { hand(response) } else { response }
}

/// 版本行末尾那两枚图标键的边长（逻辑像素）。
///
/// 行高 52、行内文字 13.5：26 见方的键既点得着，又不会把卡片撑得不像一行字。
pub const ROW_ICON_SIDE: f32 = 26.0;

/// 两枚图标键之间的缝。
pub const ROW_ICON_GAP: f32 = 2.0;

/// 一行右端一共要让出多宽（含贴边的那几像素内边距）。
///
/// 交给 [`version_item`] 的 `reserve_right` 用：行里的文字不许压到图标上面。
pub const ROW_ICONS_RESERVE: f32 = ROW_ICON_SIDE * 2.0 + ROW_ICON_GAP + 14.0;

/// 一行末尾那枚浮动图标键：齿轮（管理）与垃圾桶（删除）。
///
/// 行本身整块可点，两枚图标得**在这一行之后**才注册 —— egui 的距离相等时
/// 取最后登记的那个（也就是压在最上面的），于是指针压在图标上点到的就是
/// 图标，压在行的别处仍然选中整行。反过来先画图标再画行，行会把它们盖住。
///
/// 不 `allocate`：这是给已经画完的行补两枚图标，光标一动，下面那一行就会
/// 凭空多出一截空白。位置由调用方按行的 `rect` 算好了传进来。
pub fn row_icon_button(
    ui: &mut Ui,
    rect: Rect,
    id_salt: impl Hash + std::fmt::Debug,
    glyph: NavGlyph,
    enabled: bool,
    danger: bool,
) -> Response {
    // 灰着的时候连点击都不收：一个疏忽就会删掉一份实例。
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let response = ui.interact(rect, ui.scope_id().with(id_salt), sense);

    let hot = hover_t(
        ui.ctx(),
        response.id.with("hover"),
        enabled && response.hovered(),
    );
    let lit = hot > 0.0;
    if lit {
        let tint = if danger { DANGER_TINT } else { accent_soft() };
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(RADIUS_CONTROL),
            hover_fill(Color32::TRANSPARENT, tint, hot),
        );
    }
    let color = if !enabled {
        TEXT_FAINT
    } else if lit && danger {
        DANGER
    } else if lit {
        accent_strong()
    } else if danger {
        // 平时也给垃圾桶一点红：这一列里只有它不可逆，得先认出来。
        Color32::from_rgb(0xB0, 0x5A, 0x64)
    } else {
        TEXT_WEAK
    };
    // 图标占方键的七成：再大会顶到键的圆角上去，看着像被裁了一圈；
    // 再小，齿轮的六边形就糊成一只圆环，认不出是齿轮。
    let glyph_size = rect.width().min(rect.height()) * 0.7;
    nav_glyph(ui.painter(), rect.center(), glyph_size, glyph, color);

    if enabled { hand(response) } else { response }
}

/// 下拉框展开 / 收起各用多久（秒）。
const COMBO_ANIM_SECS: f32 = MID_SECS;

/// 一个带展开动画的下拉框，替掉 `egui::ComboBox`。
///
/// egui 自己的 `ComboBox` 走 `Popup::menu` → `Area`，开关是「这一帧画、下一帧不画」，
/// 中间没有可以插手的钩子；`Area` 的 `fade_in` 也只淡入不位移。所以这里把按钮和
/// 弹出层都自己画一遍，只为了在「画 / 不画」之间塞进一段动画：
///
/// - 位置：紧贴按钮下沿（不留缝），`constrain` 保证不越出窗口；
/// - 位移：起手时整块缩在按钮下沿后面，再沿直线拉到位（`Pull`）；
/// - 遮挡：被按钮挡着的那截靠裁剪切掉，所以是「从框里拉出来」而不是悬空淡入；
/// - 透明度：跟着同一条曲线走，拉出来的过程不会先闪一下。
///
/// 收起时反过来播一遍：`animate_bool_with_time_and_easing` 在 target 为 false 时会
/// 自动反向缓动，所以只要每帧都调一次、并在 `t` 还没归零时继续画，收起动画就能跑完。
///
/// 打开 / 关闭的判定自己管（存在 `ctx` 的 temp 数据里），因为没走 `Popup`：
/// 点按钮切换，点别处或按 Esc 收起，点菜单里任意一处也收起（等价 `CloseOnClick`）。
///
/// `menu_contents` 和 `ComboBox::show_ui` 的闭包一样，往里面摆 `combo_value` 即可
/// （要自己判点击就用 `combo_item`）。文字默认靠左；要居中用 `combo_centered`。
pub fn combo(
    ui: &mut Ui,
    id_salt: &str,
    selected_text: impl Into<egui::WidgetText>,
    width: f32,
    menu_contents: impl FnOnce(&mut Ui),
) -> Response {
    combo_impl(ui, id_salt, selected_text, width, false, false, menu_contents).text
}

/// 和 `combo` 一样，只是按钮上的字和菜单里的每一项都居中。
///
/// 资源下载页那一排筛选框宽度一样、字长短不一，靠左排会参差不齐，
/// 居中之后每颗按钮的字都落在同一条竖线上。
pub fn combo_centered(
    ui: &mut Ui,
    id_salt: &str,
    selected_text: impl Into<egui::WidgetText>,
    width: f32,
    menu_contents: impl FnOnce(&mut Ui),
) -> Response {
    combo_impl(ui, id_salt, selected_text, width, true, false, menu_contents).text
}

/// 拆开热区的下拉框：点字那半和点箭头那半是两件事。
///
/// 资源页的版本筛选要的就是这个：点版本号直接改字，点箭头才摊开菜单。
/// 原来靠菜单里多一项「自己输入…」，可玩家得先展开、再在一长串版本号里
/// 找到那一项，比直接在框上点一下多两步。
///
/// 样子、宽度、浮层全和 `combo_centered` 一样 —— 只多切了一道竖线。
/// 返回两半各自的响应：调用方得知道点的是哪一块。
///
/// 不拆的时候两半是同一个响应，所以 `combo` / `combo_centered` 直接取
/// `text` 就还原成原来那颗按钮，调用处一个字都不用改。
pub fn combo_split(
    ui: &mut Ui,
    id_salt: &str,
    selected_text: impl Into<egui::WidgetText>,
    width: f32,
    menu_contents: impl FnOnce(&mut Ui),
) -> ComboHit {
    combo_impl(ui, id_salt, selected_text, width, true, true, menu_contents)
}

/// `combo_split` 的两半：`text` 是按钮里写字那块，`arrow` 是右端箭头那块。
///
/// 两块矩形首尾相接、没有缝，加起来正好是整颗按钮。分界线落在文字区右沿，
/// 所以箭头连带它左边那道缝都归 `arrow`。
#[derive(Clone, Debug)]
pub struct ComboHit {
    pub text: Response,
    pub arrow: Response,
}

/// 浮层上沿的圆角：展开时削平接缝那两角，收起时原样还回去。
///
/// 跟着按钮那一帧的状态走，别用「点击之后」的 `open` —— 那样点下去那半秒里
/// 按钮下沿还直着、浮层上沿已经圆回来，接缝处会错开一拍。
///
/// 浮层翻到按钮上方时，接缝换到了浮层的**下沿**，要削的也就是下面那两角。
fn popup_corner_radius(open: bool, above: bool, radius: CornerRadius) -> CornerRadius {
    if !open {
        return radius;
    }
    if above {
        CornerRadius {
            sw: 0,
            se: 0,
            ..radius
        }
    } else {
        CornerRadius {
            nw: 0,
            ne: 0,
            ..radius
        }
    }
}

/// 浮层长在按钮的哪一侧。
///
/// 页面底部的下拉框（资源下载的「每页」）下面已经没有位置了，egui 会把浮层
/// 顶到按钮上方；可动画还按「从下沿拉出来」走，接缝、削角、滑入方向全是反的，
/// 看着就像浮层从按钮里倒着长出来。所以方向得先定下来，动画再跟着走。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Below,
    Above,
}

impl Side {
    /// 贴着按钮的那条边（也是浮层「从框里拉出来」的裁剪线）。
    fn seam(self, button: Rect) -> f32 {
        match self {
            Side::Below => button.bottom(),
            Side::Above => button.top(),
        }
    }

    fn pivot(self) -> egui::Align2 {
        match self {
            Side::Below => egui::Align2::LEFT_TOP,
            Side::Above => egui::Align2::LEFT_BOTTOM,
        }
    }
}

/// 下拉框大概能撑多高。
///
/// 只看滚动区的上限：菜单项少的时候浮层比这矮，按上限算最多是「本来放得下
/// 却翻上去了」；反过来估小了会在底部露出一截被窗口切掉的菜单，那才是真的
/// 点不着。宁可多翻一次。
fn menu_height_hint(ui: &Ui) -> f32 {
    ui.spacing().combo_height + ui.spacing().menu_margin.sum().y
}

/// 浮层该不该翻到按钮上方。
///
/// 下面放不下、上面放得下才翻；两边都放不下（窗口本来就比菜单矮）就留在下面，
/// 让滚动区自己去截 —— 翻上去也一样截，至少朝下的方向是玩家习惯的。
fn flip_up(button: Rect, screen: Rect, height: f32) -> bool {
    let below = screen.bottom() - button.bottom();
    let above = button.top() - screen.top();
    below < height && above > below
}

fn combo_impl(
    ui: &mut Ui,
    id_salt: &str,
    selected_text: impl Into<egui::WidgetText>,
    width: f32,
    centered: bool,
    split_click: bool,
    menu_contents: impl FnOnce(&mut Ui),
) -> ComboHit {
    let ctx = ui.ctx().clone();
    let button_id = ui.make_persistent_id(id_salt);
    let open_id = button_id.with("combo-open");
    let area_id = button_id.with("combo-popup");
    let anim_id = button_id.with("combo-anim");

    let mut open = ctx.data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
    // 收起要跑小半秒，这几帧里浮层还挂在按钮下面、上沿被裁剪线切成一条直边。
    // 所以「接缝要不要削平」不能只看 open：上一帧进度还大于零，就说明浮层仍在
    // 屏幕上，按钮的下沿也得继续直着 —— 先圆回去的话，圆角按钮下面会横着一条
    // 方角白边，还从圆角两侧露出两枚小三角，看着像两张纸错着叠在一起。
    let prev_t = ctx
        .data(|d| d.get_temp::<f32>(anim_id.with("t")))
        .unwrap_or(0.0);
    let seam_square = open || prev_t > 0.004;

    // 浮层往哪边长，按钮画之前就得知道 —— 削平的是**接缝那一侧**的两个角：
    // 往下弹削下沿，翻上去削上沿。这一步原来放在按钮之后，于是翻上去时按钮
    // 还是照旧削下沿、上沿留圆角，接缝处就露出一道月牙。
    //
    // 浮层多高要等画完才知道，所以先拿上一次展开时量到的高度；没量过就按
    // 滚动区上限估一个。估高了最多多翻一次，估矮了会在窗口底边露半截菜单。
    let height_id = button_id.with("combo-height");
    let last_height = ctx
        .data(|d| d.get_temp::<f32>(height_id))
        .unwrap_or_else(|| menu_height_hint(ui));
    // 箭头翻到哪儿，跟着浮层这一帧之前的进度走：按钮在浮层之前画，
    // 这一帧的进度还没算出来。收起时 `prev_t` 从 1 落回 0，箭头正好一路翻回去。
    let arrow_open = if open { 1.0 } else { prev_t.clamp(0.0, 1.0) };
    // 方向由按钮自己算：得先按真实尺寸把它摆出来，才知道它离窗口底边多远。
    let (hit, side) = combo_button(
        ui,
        selected_text.into(),
        width,
        ComboLook {
            open,
            seam_square,
            arrow_open,
            centered,
            split: split_click,
        },
        last_height,
    );

    // 拆过热区的按钮只认箭头那半：字那半是「就地改字」的热区，
    // 点它顺手把菜单也摊开的话，玩家刚点一下就还得再关一次。
    let asked = if split_click {
        hit.arrow.clicked()
    } else {
        hit.text.clicked()
    };
    if asked {
        // 点按钮永远是「开 / 关」。
        open = !open;
    } else if open && ui.input(|i| i.pointer.any_click() || i.key_pressed(egui::Key::Escape)) {
        // 开着的时候任何一次点击都收：点菜单项是「选完了」，点别处是
        // 「算了」。egui 的 `CloseOnClick` 就是这个语义，连点菜单里也收。
        open = false;
    }

    ctx.data_mut(|d| d.insert_temp(open_id, open));

    // 每帧都要推进一次，哪怕已经收起：最后那几帧全靠它把弹出层画完。
    // 紧贴按钮那条边：留缝的话浮层像悬在半空，从框里拉出来的感觉就断了。
    //
    // 按钮贴着窗口下沿时下面没有位置了，浮层翻到按钮上方去 —— 否则 egui 会
    // 把它硬顶上去，而动画还按「从下沿拉出来」走，接缝和滑入方向全反着。
    // 方向由按钮自己定（它知道自己的真实矩形），这里只管照着画。
    // 拆过之后 `text` 只是左半截：拿它定浮层的位置，左边和下沿照样对得上，
    // 可读起来像「浮层挂在半截按钮下面」。两块合起来才是整颗按钮。
    let button_rect = hit.text.rect.union(hit.arrow.rect);
    // 无头测试据此量浮层与按钮是否对齐；只在测试构建里记，不影响正式界面。
    #[cfg(test)]
    ctx.data_mut(|d| {
        d.insert_temp(Id::NULL.with(("combo-button-rect", id_salt)), button_rect);
    });
    // 浮层按**按钮的实际矩形**定宽，而不是按传进来的下限宽度：按钮比下限宽时
    // （文字把按钮撑大）也跟它一样宽。位置贴按钮左沿，宽度再钉死，左右沿才齐。
    let popup_width = button_rect.width();
    let pos = Pos2::new(button_rect.left(), side.seam(button_rect));
    let layer = SpringLayer::new(area_id, anim_id, open, pos)
        .pivot(side.pivot())
        .width(popup_width)
        // 从按钮那条边后面拉出来，而不是悬在缝里淡入。
        .pull_from(side.seam(button_rect), side == Side::Below);
    let shown = spring_layer(&ctx, layer, |ui| {
        egui::containers::menu::menu_style(ui.style_mut());
        // 接缝那侧两个角削平，和按钮的边对齐成一条直线：两块拼在一起才像同一个
        // 控件展开，各自留圆角就露出「两个东西」。收起时也照样削着 —— 浮层还在
        // 往回收，一圆回来接缝就断，两侧还会翘出两枚小三角。
        let corner = popup_corner_radius(
            seam_square,
            side == Side::Above,
            ui.style().visuals.menu_corner_radius,
        );
        let frame = egui::Frame::popup(ui.style()).corner_radius(corner);
        // Frame 的外沿 = 内容 + 内边距 + 描边。内容宽度取按钮宽减去这一圈，
        // 再把下限和上限一起钉死：菜单项再长也撑不宽浮层，白底左右沿和按钮
        // 严丝合缝（只钉下限的话，长选项会把浮层撑出去）。
        let chrome = frame.total_margin().sum().x;
        let content_w = (popup_width - chrome).max(0.0);
        let frame = frame.show(ui, |ui| {
            ui.set_min_width(content_w);
            ui.set_max_width(content_w);
            // 浮层右侧只有 6px 菜单边距，条子外展会越出边框；这里保持内展。
            ui.spacing_mut().scroll.bar_outer_margin = 0.0;
            egui::ScrollArea::vertical()
                .max_height(ui.spacing().combo_height)
                .show(ui, |ui| {
                    // 按钮很窄时菜单也会很窄，开着换行会把标签拆得七零八落。
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                    menu_contents(ui);
                });
        });
        // 量下这一帧浮层多高，下一帧翻不翻上去就按它算 —— 估的那个数
        // 是按滚动区上限来的，菜单项少的时候会把本来放得下的浮层翻上去。
        ctx.data_mut(|d| d.insert_temp(height_id, frame.response.rect.height()));
    });
    // 同上，测试用：记下本帧浮层区域（已收起为 `None`）。
    #[cfg(test)]
    ctx.data_mut(|d| {
        d.insert_temp(
            Id::NULL.with(("combo-popup-rect", id_salt)),
            shown.map(|r| r.response.rect),
        );
    });
    #[cfg(not(test))]
    let _ = shown;

    hit
}

/// 浮层滑出来的距离里，除了自身高度之外再留的余量。
///
/// 浮层紧贴按钮下沿，光靠自身高度刚好差一点点才全藏住；多留这几个像素
/// 是给阴影和圆角留的，起手时连描边都在按钮后面。
const PULL_MARGIN: f32 = 8.0;

/// 「从框里拉出来」：整块先藏在按钮那条边后面，再滑到位。
///
/// 藏起来的那截靠**裁剪**而不是透明度，所以看起来是被按钮挡着、一点点拉出来的，
/// 而不是在半空里凭空淡出来 —— 这是这段动画和「缩放淡入」最要紧的区别。
#[derive(Clone, Copy, Debug)]
pub struct Pull {
    /// 挡住浮层的那条横线，也就是按钮的边。
    edge: f32,
    /// 浮层在这条线下面（下拉框）还是上面（往上弹的菜单）。
    down: bool,
}

impl Pull {
    fn new(edge: f32, down: bool) -> Self {
        Self { edge, down }
    }

    /// `t = 0` 时整块还藏在按钮后面，`t = 1` 正好就位。
    ///
    /// 滑多远得等浮层画完、量出高度才知道，所以 `height` 是这时候传进来的；
    /// 加上 `PULL_MARGIN` 之后，起手时它连圆角和阴影都在线里侧。
    fn offset(&self, t: f32, height: f32) -> Vec2 {
        let hidden = (height + PULL_MARGIN) * (1.0 - t);
        Vec2::new(0.0, if self.down { -hidden } else { hidden })
    }

    /// 只留这条线外侧的部分：线里侧的那截算「还在按钮里」。
    ///
    /// 浮层被窗口挤得离按钮远了（贴着窗口底边时 egui 会把它往上推），那条线就
    /// 退回浮层自己靠近按钮的那条边 —— 否则会被切掉半截。
    fn clip(&self, bounds: Rect) -> Rect {
        if self.down {
            let line = self.edge.min(bounds.top());
            Rect::from_min_max(Pos2::new(bounds.left(), line), bounds.max)
        } else {
            let line = self.edge.max(bounds.bottom());
            Rect::from_min_max(bounds.min, Pos2::new(bounds.right(), line))
        }
    }
}

/// 一层带弹性进出动画的浮层要摆在哪儿、什么时候画。
///
/// 参数太多，攒成一个结构体，调用处才看得懂每个数是干什么的。
pub struct SpringLayer {
    /// 浮层自己的 `Id`，也决定它的层级。
    pub area_id: Id,
    /// 动画进度存在这个 `Id` 下面。
    pub anim_id: Id,
    /// 这一帧想不想让它开着。
    pub open: bool,
    /// 浮层贴着哪个点长出来（同时是缩放的圆心）。
    pub pos: Pos2,
    /// 浮层的哪个角对准 `pos`。
    pub pivot: Align2,
    /// 想要的最小宽度；`None` 就让内容自己撑。
    pub width: Option<f32>,
    /// 从哪条线后面拉出来。
    ///
    /// `None` 就不裁剪，改用缩放 + 淡入：整块始终完整，四角都在。
    pub pull: Option<Pull>,
    /// 缩放淡入时额外往「长出来的方向」偏多少像素。
    pub drift: f32,
}

impl SpringLayer {
    pub fn new(area_id: Id, anim_id: Id, open: bool, pos: Pos2) -> Self {
        Self {
            area_id,
            anim_id,
            open,
            pos,
            pivot: Align2::LEFT_TOP,
            width: None,
            pull: None,
            drift: 0.0,
        }
    }

    pub fn pivot(mut self, pivot: Align2) -> Self {
        self.pivot = pivot;
        self
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    /// 让浮层从 `edge` 这条线后面拉出来。
    ///
    /// `edge` 是按钮的那条边（下拉框传下边，往上弹的菜单传上边），`down` 说浮层
    /// 往哪边长。滑多远由浮层自己的高度算，所以不用在这里给数。
    pub fn pull_from(mut self, edge: f32, down: bool) -> Self {
        self.pull = Some(Pull::new(edge, down));
        self
    }

    /// 不从按钮后面拉，改成缩放 + 淡入，并额外往出长的那边偏 `drift` 像素。
    ///
    /// 裁剪式「拉出来」只适合按钮和浮层一样宽的场合（下拉框）：裁剪线横在浮层
    /// 底下，按钮会替它把那截直边挡住。按钮比浮层窄的时候没人挡，浮层两条底边
    /// 就被齐刷刷切平，看着像卡片被削掉一截 —— 首页那枚三条杠按钮就是这么露馅的。
    /// 这种地方用这个：四角始终完整，靠缩放交代「从按钮那个角长出来」。
    pub fn drift(mut self, drift: f32) -> Self {
        self.drift = drift;
        self
    }
}

/// 缩放淡入的变换：`t = 0` 时缩到 94% 并往 `origin` 那边偏，`t = 1` 归位。
fn spring_transform(t: f32, origin: Pos2, drift: f32) -> egui::emath::TSTransform {
    let scale = 0.94 + 0.06 * t;
    let mut translation = origin.to_vec2() * (1.0 - scale);
    translation.y += drift * (1.0 - t);
    egui::emath::TSTransform::new(translation, scale)
}

/// 画一层带弹性进出动画的浮层，返回它的 `InnerResponse`（拿得到矩形）。
///
/// 收起时 `open` 是 false，但动画还没播完，所以还要继续画几帧；真播完了返回
/// `None`。开 / 关的判定由调用方负责，这里只管画。
pub fn spring_layer<R>(
    ctx: &egui::Context,
    layer: SpringLayer,
    content: impl FnOnce(&mut Ui) -> R,
) -> Option<egui::InnerResponse<R>> {
    let SpringLayer {
        area_id,
        anim_id,
        open,
        pos,
        pivot,
        width,
        pull,
        drift,
    } = layer;

    // 「拉出来」用两头慢、中间快的曲线：起手像被拽了一下才动，收尾自己滑进去。
    // `back_out` 前段冲得太狠（两成时间就走完九成距离），看着像硬切，不能用来算位移。
    let easing: fn(f32) -> f32 = if pull.is_some() {
        egui::emath::easing::quadratic_in_out
    } else {
        egui::emath::easing::back_out
    };
    let t = ctx.animate_bool_with_time_and_easing(anim_id, open, COMBO_ANIM_SECS, easing);
    let alpha = t.clamp(0.0, 1.0);
    // 把这一帧的进度记到 ctx 上：调用方下一帧要靠它判断「浮层还挂在屏幕上没有」，
    // 好决定接缝两侧什么时候才能各自圆回去。取不到就是还没动过，按 0 算。
    ctx.data_mut(|d| d.insert_temp(anim_id.with("t"), alpha));

    if !open && alpha <= 0.004 {
        return None;
    }

    let mut area = egui::Area::new(area_id)
        .order(egui::Order::Foreground)
        .fixed_pos(pos)
        .pivot(pivot)
        .constrain(true)
        // 淡入由下面那条曲线负责，不要 egui 自带的那一份，否则两层叠起来。
        .fade_in(false)
        // 收起动画那几帧不吃点击：那时候用户已经点了别处，
        // 挡在上面会把这一下吞掉。
        .interactable(open);
    if let Some(width) = width {
        area = area.default_width(width);
    }

    Some(area.show(ctx, |ui| {
        // 拉出来这段不靠透明度：整块本来就被按钮挡着，再淡入就成了「凭空显形」，
        // 和「从框里滑出来」正好相反。不裁剪那种才继续用缩放 + 淡入。
        let transform = if pull.is_none() {
            ui.multiply_opacity(alpha);
            Some(spring_transform(t, pos, drift))
        } else {
            None
        };
        let layer_id = ui.layer_id();
        let start = ctx.graphics(|g| {
            g.get(layer_id)
                .map_or(ShapeIdx(0), |list| list.next_idx())
        });
        // 只取内容的结果；外层 InnerResponse 的矩形是 Area 的，调用方要的是内容那个。
        let inner = match transform {
            Some(transform) => ui.with_visual_transform(transform, content).inner,
            None => content(ui),
        };
        if let Some(pull) = pull {
            let bounds = ui.min_rect();
            let clip = pull.clip(bounds);
            let offset = pull.offset(t.clamp(0.0, 1.0), bounds.height());
            if offset != Vec2::ZERO {
                // 画完再统一挪：裁剪线得钉在按钮边上不动，只有图形往外走，看着
                // 才像从按钮里被拉出来。所以不能用 with_visual_transform ——
                // 它连裁剪框一起搬，挪完就露不出这条边了。
                //
                // 但每条形状自己的裁剪框必须跟着挪：滚动区留在原位的话，被滚出
                // 列表那一截字会被挪回框里、露在白底外面（只剩字没有底）。
                // 顺序是「先跟着挪，再和钉死的那条线取交集」。
                ctx.graphics_mut(|g| {
                    let list = g.entry(layer_id);
                    let end = list.next_idx();
                    for i in start.0..end.0 {
                        list.mutate_shape(ShapeIdx(i), |shape| {
                            shape.shape.translate(offset);
                            shape.clip_rect = shape.clip_rect.translate(offset).intersect(clip);
                        });
                    }
                });
            }
        }
        inner
    }))
}

/// 下拉菜单里的一行：整行铺满、字居中，选中时垫一层强调色。
///
/// 和 `ui.selectable_label` 的区别只在「整行 + 居中」——下拉框的宽度是固定的，
/// 让每一项都撑满整行，鼠标随便点哪儿都算点中，看着也整齐。
///
/// 只报「点没点中」，不报「值变没变」—— 值的事交给 `combo_value`。
pub fn combo_item(ui: &mut Ui, selected: bool, text: &str) -> Response {
    // 菜单项只占浮层给它的宽度：超长的选项在行内单行截断（带省略号），
    // 行高不变、整行仍可点；不能再拿文字宽度去撑浮层。
    let width = ui.available_width().max(1.0);
    let galley = egui::WidgetText::from(text).into_galley(
        ui,
        Some(egui::TextWrapMode::Truncate),
        width,
        TextStyle::Button,
    );
    let height = galley.size().y + ui.spacing().button_padding.y * 2.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());

    let visuals = ui.style().interact_selectable(&response, selected);
    // 下拉项整行高亮，指针扫过一串版本号时不再一格一格地闪。
    let hot = hover_t(
        ui.ctx(),
        response.id.with("hover"),
        !selected && response.hovered(),
    );
    if selected || hot > 0.0 {
        let fill = if selected {
            visuals.weak_bg_fill
        } else {
            hover_fill(Color32::TRANSPARENT, visuals.weak_bg_fill, hot)
        };
        ui.painter().rect_filled(rect, visuals.corner_radius, fill);
    }
    let pos = Pos2::new(
        rect.center().x - galley.size().x * 0.5,
        rect.center().y - galley.size().y * 0.5,
    );
    ui.painter().galley(pos, galley, visuals.text_color());

    response
}

/// 下拉菜单里的一个可选值：选中就写回去，并像 `selectable_value` 一样
/// 在值真的变了时把 `changed` 打开。
pub fn combo_value<T: PartialEq + Clone>(ui: &mut Ui, current: &mut T, value: T, text: &str) -> Response {
    let selected = *current == value;
    let mut response = combo_item(ui, selected, text);
    if response.clicked() && !selected {
        *current = value;
        response.mark_changed();
    }
    response
}

/// 按钮里文字与右端箭头之间那道缝。
///
/// 原来只是把 `icon_width` 从可用宽度里减掉，剩下的全给文字，于是窄按钮上
/// （资源下载页那个「每页 20」只有 52 宽）两者刚好贴在一起，箭头几乎压在数字上。
/// 缝写成一个常量，宽度够不够一眼能看出来。
///
/// 放在模块级而不是函数里：宽度公式和验证它的用例得用同一个数，
/// 各写一份的话，改了实现忘了改用例，用例就会「通过」却验错了东西。
const ARROW_GAP: f32 = 7.0;

/// 居中标签与右端箭头之间至少留出的缝。
///
/// 比顶格时用的 `ARROW_GAP` 略窄：「全部版本」这类四个字的标签在 112 宽的
/// 胶囊里，只有把右侧留白压到 4px 才能在整颗胶囊里真正居中，同时仍不压到箭头。
/// 再长的标签（如「全部加载器」）居中会碰箭头，就贴着这条最小缝往左让。
const CENTER_MIN_GAP: f32 = 4.0;

/// 居中标签的胶囊至少要多宽：文字两边各留出内边距、箭头与最小间距。
///
/// 调用处按标签文字量给居中胶囊定宽时用它算（再夹到自己的上下限里）：
/// 宽度够的话标签就能落在胶囊正中，不会为了避开箭头被挤偏。
pub fn centered_label_width(ui: &Ui, text_width: f32) -> f32 {
    let pad = ui.spacing().button_padding.x;
    let arrow = ui.spacing().icon_width;
    text_width + 2.0 * (pad + arrow + CENTER_MIN_GAP)
}

/// `combo` 的那颗按钮：白底细边，右边一枚小箭头，样子和 `ComboBox` 一模一样。
///
/// `centered` 时字落在按钮正中；否则照旧从左边距起笔。
///
/// `seam_square` 说下沿要不要削平：不光是展开时，收起动画没走完之前也得削着。
/// 浮层还在下面、按钮下沿已经圆回去的话，接缝两侧会露出两枚小三角。
///
/// `arrow_open` 是右端那枚箭头的展开程度（0 = 朝下、1 = 朝上）。它取的是
/// **上一帧**的浮层进度：按钮画在浮层之前，这一帧的进度还没算出来。
/// 一帧的滞后在中档那 0.20 秒里看不出来，而箭头跟着真实进度连续翻面，
/// 比「点一下就从下跳到上」自然得多。
/// 下拉框按钮这一帧的外观：开没开、接缝削不削、箭头翻到哪儿。
///
/// 攒成一个结构体是因为这些数总是同进同出，一个一个摆成参数的话，
/// 八个位置参数读起来全是 bool，调用处谁在哪儿都看不出来。
#[derive(Clone, Copy, Debug)]
struct ComboLook {
    open: bool,
    seam_square: bool,
    arrow_open: f32,
    centered: bool,
    /// 要不要把「字」和「箭头」拆成两个热区（见 `combo_split`）。
    split: bool,
}

fn combo_button(
    ui: &mut Ui,
    text: egui::WidgetText,
    width: f32,
    look: ComboLook,
    popup_height: f32,
) -> (ComboHit, Side) {
    let ComboLook {
        open,
        seam_square,
        arrow_open,
        centered,
        split,
    } = look;
    let pad = ui.spacing().button_padding;
    let arrow_w = ui.spacing().icon_width;
    let inner_w = (width - pad.x * 2.0 - arrow_w - ARROW_GAP).max(20.0);
    // 居中模式允许文字多占一点右侧留白（`CENTER_MIN_GAP` 比 `ARROW_GAP` 窄），
    // 只要不压到箭头就不必为了那几像素去截断。
    let fit_w = if centered {
        (width - pad.x * 2.0 - arrow_w - CENTER_MIN_GAP).max(20.0)
    } else {
        inner_w
    };

    // 先按不换行量一遍：文字比给定宽度短，按钮就跟着文字长；
    // 长了才截断，行高才不会因为换行而变。
    let natural = text.clone().into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        egui::TextStyle::Button,
    );
    let galley = if natural.size().x <= fit_w {
        natural
    } else {
        text.into_galley(
            ui,
            Some(egui::TextWrapMode::Truncate),
            inner_w,
            egui::TextStyle::Button,
        )
    };

    let size = Vec2::new(
        (pad.x * 2.0 + galley.size().x + ARROW_GAP + arrow_w).max(width),
        (galley.size().y + pad.y * 2.0).max(ui.spacing().interact_size.y),
    );
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());

    // 拆热区只在调用方要的时候做：多两次 `interact` 就把那两块从按钮自己的
    // `Sense::click` 里挖走了，按钮的响应收不到落在那儿的点击。普通下拉框
    // 不需要分，白丢命中判定不划算。
    //
    // 分界线落在「文字区右沿」：左边那块一直铺到箭头左边那道缝的起点，
    // 右边那块连缝带箭头一起收 —— 中间不留谁都不管的一像素。
    let hit = if split {
        let arrow_w_hit = (arrow_w + ARROW_GAP + pad.x).min(rect.width() * 0.5);
        let arrow_hit_rect = Rect::from_min_max(
            Pos2::new(rect.right() - arrow_w_hit, rect.top()),
            rect.max,
        );
        let text_hit_rect = Rect::from_min_max(
            rect.min,
            Pos2::new(rect.right() - arrow_w_hit, rect.bottom()),
        );
        let text = ui.interact(text_hit_rect, response.id.with("text"), Sense::click());
        let arrow = ui.interact(arrow_hit_rect, response.id.with("arrow"), Sense::click());
        ComboHit { text, arrow }
    } else {
        ComboHit {
            text: response.clone(),
            arrow: response,
        }
    };

    // 浮层往哪边长：按钮摆好之后才知道它离窗口底边多远。
    let side = if flip_up(rect, ui.ctx().content_rect(), popup_height) {
        Side::Above
    } else {
        Side::Below
    };

    // 拆过热区之后不能再用 `Style::interact(&response)`：按钮自己的响应只认得
    // 没被挖走的那一小块，鼠标压在字上时它还是「没悬停」，整颗按钮不会亮。
    // 按两半合起来判，顺序照抄 egui：按下 > 悬停 > 常态。
    let active = hit.text.is_pointer_button_down_on() || hit.arrow.is_pointer_button_down_on();
    let hovered = hit.text.hovered() || hit.arrow.hovered();
    let visuals = if open {
        ui.style().visuals.widgets.open
    } else if active {
        ui.style().visuals.widgets.active
    } else if hovered {
        ui.style().visuals.widgets.hovered
    } else {
        ui.style().visuals.widgets.inactive
    };

    // 接缝没散之前把**接缝那一侧**的两个角削平：浮层往下弹时贴的是按钮下沿，
    // 翻上去时贴的是上沿。留圆角会在接缝处露出两道月牙形的缺口，看着像
    // 「浮层掉在按钮旁边」而不是「从框里长出来」。
    let corner = if seam_square {
        match side {
            Side::Below => CornerRadius {
                sw: 0,
                se: 0,
                ..visuals.corner_radius
            },
            Side::Above => CornerRadius {
                nw: 0,
                ne: 0,
                ..visuals.corner_radius
            },
        }
    } else {
        visuals.corner_radius
    };

    let painter = ui.painter();
    painter.rect(
        rect,
        corner,
        visuals.weak_bg_fill,
        visuals.bg_stroke,
        StrokeKind::Inside,
    );

    let text_left = if centered {
        // 居中模式：字心对准**整颗胶囊**的中线（菜单项的文字也是整行居中，
        // 两者于是落在同一条竖线上）。右边至少离箭头 `CENTER_MIN_GAP`，
        // 文字长到居中会碰箭头时，就贴着这条缝往左让，绝不去压箭头；
        // 被截断的长标签同样落在这条缝的左边，不会盖到箭头上。
        let min_left = rect.left() + pad.x;
        let max_left = (rect.right() - pad.x - arrow_w - CENTER_MIN_GAP - galley.size().x)
            .max(min_left);
        (rect.center().x - galley.size().x * 0.5).clamp(min_left, max_left)
    } else {
        // 顶格模式保持原样：从左边距起笔，右边给箭头和 `ARROW_GAP` 留着。
        rect.left() + pad.x
    };
    let text_pos = Pos2::new(text_left, rect.center().y - galley.size().y * 0.5);
    let text_clip = Rect::from_min_max(
        Pos2::new(text_left - 1.0, rect.top()),
        Pos2::new(text_left + galley.size().x + 1.0, rect.bottom()),
    );
    painter
        .with_clip_rect(text_clip)
        .galley(text_pos, galley, visuals.fg_stroke.color);

    // 右端那枚箭头用折线画，而不是 egui 默认的实心小三角：
    // 它要跟着浮层的展开进度一路翻面，实心三角只能整块旋转，
    // 转起来像一枚在原地打滚的图钉；折线箭头能像 `chevron_glyph` 那样
    // 把尖端从下方挪到上方，中途那几帧是「正在翻」而不是「正在转」。
    let arrow_rect = Rect::from_center_size(
        Pos2::new(rect.right() - pad.x - arrow_w * 0.5, rect.center().y),
        Vec2::splat(arrow_w),
    );
    chevron_glyph(
        painter,
        arrow_rect.center(),
        arrow_open,
        visuals.fg_stroke.color,
    );

    (hit, side)
}

/// 账户头像：有皮肤就画那张脸，没有就画个首字母占位。
///
/// 离线名字背后没有皮肤服务器可查，所以离线账户永远走首字母那条路 ——
/// 这不是「没加载出来」的兜底，而是它本来就没有皮肤。
pub fn draw_avatar(ui: &mut Ui, rect: egui::Rect, name: &str, skin: Option<&egui::TextureHandle>) {
    let painter = ui.painter();
    let round = if rect.width() > 8.0 {
        rect.width() * crate::AVATAR_ROUNDING
    } else {
        rect.width() * 0.5
    };
    let corner = CornerRadius::same(round.round().max(1.0) as u8);
    // 一圈极淡的描边：皮肤底色常常和卡片一样白，没有这条线头像会糊在背景里
    let ring = Stroke::new(1.0, Color32::from_black_alpha(38));
    match skin {
        Some(texture) => {
            // 3D 头像的纹理比脸大一圈（脸 32 + 两侧留白）。按边长放大画，
            // 脸就还是 rect 那么大 —— 多出来的那圈壳自然溢出到外面。
            let size = texture.size_vec2();
            let ratio = if size.x > 0.0 {
                size.x / aicraft_core::skin::HEAD_PX as f32
            } else {
                1.0
            };
            let draw = egui::Rect::from_center_size(rect.center(), rect.size() * ratio);
            painter.image(
                texture.id(),
                draw,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
            // 纯 2D 才描边：3D 头像的边界已经由那圈壳自己交代了，
            // 再画一圈线会横穿在壳上。
            if (ratio - 1.0).abs() < 0.01 {
                painter.rect_stroke(rect, corner, ring, StrokeKind::Inside);
            }
        }
        None => {
            painter.rect_filled(rect, corner, accent_soft());
            painter.rect_stroke(rect, corner, ring, StrokeKind::Inside);
            let letter = name
                .chars()
                .next()
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_else(|| "?".to_string());
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                letter,
                FontId::new(13.0, egui::FontFamily::Proportional),
                accent_strong(),
            );
        }
    }
}

/// 账户页左栏的第一项：当前在用的账号，这一项本身就是「已保存账户」。
///
/// 头像、名字、类型挤在一行 34 高的导航行里，字只好缩一号；
/// 选中底照旧由 [`NavHighlight`] 统一挪过去，这里只画悬停浅底。
pub fn account_item(
    ui: &mut Ui,
    name: &str,
    kind: &str,
    skin: Option<&egui::TextureHandle>,
    selected: bool,
) -> Response {
    // 比下面几个页签高一头：头像要塞得进去，选中底也该跟着撑开。
    let (rect, response, color) = nav_row(ui, 42.0, selected);
    let avatar = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 18.0, rect.center().y),
        Vec2::splat(26.0),
    );
    draw_avatar(ui, avatar, name, skin);
    let text_left = avatar.right() + 8.0;
    let painter = ui.painter().with_clip_rect(egui::Rect::from_min_max(
        egui::pos2(text_left, rect.top()),
        egui::pos2(rect.right() - 4.0, rect.bottom()),
    ));
    if kind.is_empty() {
        painter.text(
            egui::pos2(text_left, rect.center().y),
            Align2::LEFT_CENTER,
            name,
            FontId::new(13.0, egui::FontFamily::Proportional),
            color,
        );
    } else {
        painter.text(
            egui::pos2(text_left, rect.center().y - 1.0),
            Align2::LEFT_BOTTOM,
            name,
            FontId::new(12.5, egui::FontFamily::Proportional),
            color,
        );
        painter.text(
            egui::pos2(text_left, rect.center().y + 1.0),
            Align2::LEFT_TOP,
            kind,
            FontId::new(9.5, egui::FontFamily::Proportional),
            TEXT_FAINT,
        );
    }
    hand(response)
}

/// 侧栏那块会滑动的选中底。
///
/// 选中底不是「每行各画各的」：整栏只有一块，换项的时候它从旧的一行
/// 滑到新的一行，中途还看得见它在动。
///
/// 做法是先占一个空图形槽（[`egui::Shape::Noop`]），等这一栏所有行都量完、
/// 知道目标在哪一行了，再把这个槽换成真正的圆角块。槽位占在文字之前，
/// 所以它永远垫在字下面，不用操心谁盖住谁。
pub struct NavHighlight {
    slot: ShapeIdx,
    /// 底要去的那一行。用 `Cell` 而不是 `&mut`：两层导航是各自的闭包，
    /// 一块底却要两边都看得见，`&NavHighlight` 是可复制的，传起来最省事。
    target: std::cell::Cell<Option<Rect>>,
}

impl NavHighlight {
    /// 在这一栏开始之前占位。
    pub fn begin(ui: &Ui) -> Self {
        Self {
            slot: ui.painter().add(egui::Shape::Noop),
            target: std::cell::Cell::new(None),
        }
    }

    /// 报告一行的位置；`selected` 为真的那一行就是底要去的地方。
    pub fn row(&self, rect: Rect, selected: bool) {
        if selected {
            self.target.set(Some(rect));
        }
    }

    /// 收尾：把底画出来。
    ///
    /// 动画的值是「底的中线该在哪」，不是「离目标还差多少」——这样中途改
    /// 主意再点另一行时，它会从当前所在的位置接着走，而不是跳回起点。
    ///
    /// `animate` 为假时用 0 时长补间：值是立刻落到目标的，但 egui 里记的
    /// 那个数也跟着更新了 —— 否则关掉动画玩一会儿再打开，底会从很久以前
    /// 停的那一行一路滑过来。
    pub fn finish(&self, ui: &Ui, id: egui::Id, animate: bool) {
        let Some(rect) = self.target.get() else {
            return;
        };
        let secs = if animate { NAV_SLIDE_SECS } else { 0.0 };
        let center_y = ui
            .ctx()
            .animate_value_with_time(id, rect.center().y, secs);
        let block = nav_highlight_rect(rect, center_y);
        ui.painter().set(
            self.slot,
            egui::Shape::rect_filled(block, CornerRadius::same(RADIUS_CONTROL), accent_soft()),
        );
    }
}

/// 选中底最后落在哪：横竖尺寸都照目标那一行，纵向中线换成动画给的值。
///
/// 只动纵向：侧栏只有一列，横向永远整行铺满，不需要跟着滑。
pub fn nav_highlight_rect(row: Rect, center_y: f32) -> Rect {
    Rect::from_center_size(Pos2::new(row.center().x, center_y), row.size())
}

/// 导航行的公共底子：撑满宽度的一块可点区，返回位置与配色。
///
/// 主侧边栏的三种行（带图标的、二级项的、纯文字的）只有高度和字距不同，
/// 悬停与选中这两件事一模一样；抽出来省得改配色时要改三处。
///
/// 选中底不在这里画：整栏只有一块，得等所有行都排完才知道它在哪一行
/// （见 [`NavHighlight`]）。这里只画悬停那种「只在指针下才出现」的浅底。
fn nav_row(ui: &mut Ui, height: f32, selected: bool) -> (Rect, Response, Color32) {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::click());

    // 悬停底色 120ms 淡进来，挪开时同样淡回去；选中行不参与。
    let hot = hover_t(
        ui.ctx(),
        response.id.with("hover"),
        !selected && response.hovered(),
    );
    if hot > 0.0 {
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(RADIUS_CONTROL),
            hover_fill(Color32::TRANSPARENT, CARD_HOVER, hot),
        );
    }

    let color = if selected { accent_strong() } else { TEXT_WEAK };
    (rect, response, color)
}

/// 左侧导航的一项：选中时深绿字，平时只是灰字。
///
/// 选中那块浅绿底不归它画 —— 整栏只有一块，由 [`NavHighlight`] 统一挪过去；
/// 调用方把返回值里的 `rect` 报给那块底就行。
///
/// 不带图标 —— 账户页、管理页的左栏用它，那里的条目标题本身已经说得很清楚，
/// 配图标反而更花。主侧边栏请用 [`nav_item_glyph`]。
pub fn nav_item(ui: &mut Ui, text: &str, selected: bool, centered: bool) -> Response {
    let (rect, response, color) = nav_row(ui, 34.0, selected);
    // 居中的那几栏（管理页）字都围着中轴排，整列看着才是一条竖线；
    // 账户页那栏顶上还有头像行，字居中会跟头像错开，所以留给它顶格。
    let (pos, align) = if centered {
        (rect.center(), Align2::CENTER_CENTER)
    } else {
        (rect.left_center() + Vec2::new(14.0, 0.0), Align2::LEFT_CENTER)
    };
    ui.painter().text(
        pos,
        align,
        text,
        FontId::new(13.0, egui::FontFamily::Proportional),
        color,
    );

    hand(response)
}

/// 一行看起来就是按钮的文字：平时只有字，指针一上来浮出浅底和圆角。
///
/// 用它替代「`Label` + `Sense::click()`」那种写法 —— 后者严格说也能点，
/// 但悬停时毫无变化、指针也不变形，看着像一段不小心能按的文字。
/// 这里补上三件该有的信号：底色、圆角、手型光标。
///
/// `selected` 用 [`nav_item`] 同一套配色（浅绿底 + 深绿字），
/// 这样它和左栏那些真正的页签看起来才是一家。
pub fn text_button(ui: &mut Ui, text: &str, selected: bool) -> Response {
    // 走 `into_galley` 而不是 `painter().layout_no_wrap`：后者拿不到
    // `strong` 这类文本样式，字会明显比原来的标题轻一档。
    let galley = egui::WidgetText::from(RichText::new(text).size(15.0).strong()).into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        egui::TextStyle::Body,
    );
    // 左右各留 8px：文字紧贴边框时，底色看着像把字框住了。
    let size = Vec2::new(galley.size().x + 16.0, galley.size().y + 6.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());

    // 选中优先于悬停：已经在这一页上了，再显示「可点」的浅灰反而糊。
    let hot = hover_t(
        ui.ctx(),
        response.id.with("hover"),
        !selected && response.hovered(),
    );
    let fill = if selected {
        accent_soft()
    } else {
        hover_fill(Color32::TRANSPARENT, CARD_HOVER, hot)
    };
    if fill != Color32::TRANSPARENT {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), fill);
    }
    let pos = rect.center() - galley.size() / 2.0;
    let color = if selected { accent_strong() } else { TEXT };
    ui.painter().galley(pos, galley, color);

    hand(response)
}

/// 开关拨动的时长（秒）。
///
/// 再快就只剩「跳一下」，看不出弹回来的那半下；0.30 秒够圆点冲到头的时候
/// 往回蹭一截，又不会让人以为卡住了。
pub const SWITCH_ANIM_SECS: f32 = SLOW_SECS;

/// 开关的弹性曲线：前段冲得快，末端冲过头一点再收回来。
///
/// 形状就是 `egui::emath::easing::back_out`（`1 + (S+1)u³ + S·u²`，`u = t-1`），
/// 只是把过冲系数 S 从 1.7 抬到 2.2：开关的行程只有 15px，1.7 那点点过冲肉眼
/// 看不出来，2.2 的峰值约 15%（2.3px），刚好让圆点顶到沟槽边上再退回来。
/// 见 `the_switch_bounce_overshoots_then_settles`。
fn switch_bounce(t: f32) -> f32 {
    const S: f32 = 2.2;
    let t = t.clamp(0.0, 1.0) - 1.0;
    (1.0 + (S + 1.0) * t * t * t + S * t * t).clamp(-0.5, 1.5)
}

/// 一个开关：左边是文字，右边是沟槽 + 圆点。
///
/// 这一版只画，不改值——调用方拿到 `clicked()` 自己去处理。因为用在
/// 「按下去就不可逆」的地方，得先弹确认框，不能让开关自己先翻过去。
///
/// `on` 就是当前显示的样子：确认之前它不会因为点了就动。真翻了，圆点会带着
/// 一点过冲弹过去，沟槽底色跟着从灰到强调色一起走 —— 方向和收尾都交给
/// `animate_bool_with_time_and_easing`，关掉动画时则一步到位。
pub fn switch(ui: &mut Ui, text: &str, on: bool, enabled: bool) -> Response {
    const TRACK_W: f32 = 34.0;
    const TRACK_H: f32 = 19.0;
    const KNOB: f32 = 15.0;
    // 跟图标键一样高：同一行里并排站着，中心必须落在同一条线上。
    const ROW_H: f32 = ROW_CONTROL_H;
    const KNOB_INSET: f32 = 2.0;

    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_H), Sense::click());

    let response = if enabled {
        response
    } else {
        ui.interact(rect, response.id, Sense::hover())
    };

    // 圆点走到哪一档：0 在左（关）、1 在右（开），途中会略微越过这两头。
    //
    // 只在「会动」的时候问动画管理器要值：过渡动画关掉、或者开关本身不可点，
    // 都直接取目标档，否则这一帧还会停在曲线的半路上，等于没关掉动画。
    let travel = if enabled && animations_on() {
        ui.ctx().animate_bool_with_time_and_easing(
            response.id.with("switch-travel"),
            on,
            SWITCH_ANIM_SECS,
            switch_bounce,
        )
    } else if on {
        1.0
    } else {
        0.0
    };

    let track = Rect::from_min_size(
        Pos2::new(rect.right() - TRACK_W, rect.center().y - TRACK_H / 2.0),
        Vec2::new(TRACK_W, TRACK_H),
    );
    // 底色用钳住的进度：过冲那两像素不该让颜色越过目标色再退回来。
    let settled = travel.clamp(0.0, 1.0);
    let fill = if !enabled {
        Color32::from_rgb(0xE6, 0xEC, 0xF3)
    } else {
        // 关着的轨道在指针压上来时先暗一档，再随开关进度染成主题色 ——
        // 两段都是插值，颜色不会在指针进出时闪一下。
        let hot = hover_t(ui.ctx(), response.id.with("hover"), response.hovered());
        let off = hover_fill(
            Color32::from_rgb(0xDD, 0xE5, 0xEF),
            Color32::from_rgb(0xC9, 0xD6, 0xE4),
            hot,
        );
        mix_color(off, accent_fill(), settled)
    };
    ui.painter()
        .rect_filled(track, CornerRadius::same((TRACK_H / 2.0) as u8), fill);

    // 两头的落位各留 2px 边，过冲时再钳回「圆点刚好贴着沟槽内沿」：
    // 曲线会越过目标一点点，但圆点绝不能从胶囊里探出头去。
    let left_x = track.left() + KNOB / 2.0 + KNOB_INSET;
    let right_x = track.right() - KNOB / 2.0 - KNOB_INSET;
    let knob_x = (left_x + (right_x - left_x) * travel).clamp(
        track.left() + KNOB / 2.0,
        track.right() - KNOB / 2.0,
    );
    ui.painter().circle_filled(
        Pos2::new(knob_x, track.center().y),
        KNOB / 2.0,
        if enabled {
            Color32::WHITE
        } else {
            Color32::from_rgb(0xF7, 0xFA, 0xFC)
        },
    );

    if !text.is_empty() {
        let color = if enabled { TEXT } else { TEXT_FAINT };
        ui.painter().text(
            Pos2::new(rect.left(), rect.center().y),
            Align2::LEFT_CENTER,
            text,
            FontId::new(12.0, egui::FontFamily::Proportional),
            color,
        );
    }

    if enabled {
        hand(response)
    } else {
        response
    }
}

/// 一条按帧累加的动画时钟。
///
/// 早先各处存的是 `std::time::Instant`，进度靠 `elapsed()` 现算。那样有两个毛病：
/// 一是窗口被拖住、切到后台再回来时，中间隔了多久就一口气跳多远，动画直接演完；
/// 二是同一帧里几处各读一次墙钟，它们之间会差出零点几毫秒，本该同步的两条线
/// 对不齐。改成每帧把 `dt` 加进来，动画的进度就只跟「画了几帧、每帧多久」有关，
/// 跟墙钟无关 —— 掉帧时它慢一点，但不会跳。
///
/// 每帧最多前进 1/30 秒：真掉到 20fps 以下时宁可让动画拖长，也不要它一格跨完。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Clock {
    elapsed: f32,
    /// 已经走过第一帧了没。
    ///
    /// 第一帧的 `dt` 记的是「这件事发生之前」过去的时间 —— 时钟是那一刻才建起来的，
    /// 把这一格算进去，动画一出生就凭空多走了十几毫秒，弹窗第一帧就不再是从起始
    /// 尺寸画起的。所以第一次 `dt` 只把开关打开，不推进。
    started: bool,
}

impl Clock {
    /// 从零开始的一块钟（刚起跑那一刻用）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 推进一帧，返回**这一帧**走了多久（秒，最多 1/30）。
    ///
    /// 只用一次 `stable_dt`：那是 egui 自己按「这一帧实际隔了多久」夹好的值，
    /// 拖动窗口、切后台回来时它给的是一个稳定的小值，不是真实的长间隔。
    pub fn dt(&mut self, ctx: &egui::Context) -> f32 {
        if !self.started {
            self.started = true;
            return 0.0;
        }
        let dt = ctx.input(|i| i.stable_dt).clamp(0.0, 1.0 / 30.0);
        self.elapsed += dt;
        dt
    }

    /// 推进一帧，返回从起跑到现在的秒数。
    pub fn tick(&mut self, ctx: &egui::Context) -> f32 {
        self.dt(ctx);
        self.elapsed
    }

    /// 已经走了多少秒，不推进。
    pub fn elapsed(&self) -> f32 {
        self.elapsed
    }

    /// 测试用：直接摆到某个时刻，省得跑几百帧才走到。
    #[cfg(test)]
    pub fn at(secs: f32) -> Self {
        Self {
            elapsed: secs,
            started: true,
        }
    }
}

/// 侧栏选中底滑动过去的时长（秒）。
///
/// 再长就像在拖影，再短就只剩「闪一下」——0.20 秒刚好够眼睛跟上它去了哪一行。
pub const NAV_SLIDE_SECS: f32 = MID_SECS;

// ---- 启动入场 ----

/// 启动时那三块（侧栏、版本卡片、右下按钮）一起弹出来的时长（秒）。
///
/// 三块同时起跑、同时落位，所以只有一个时长。
///
/// 0.9 秒：原先 0.5 秒，配上三次缓出之后**真正在动的时间只有头 0.25 秒**——
/// 剩下那截位移已经走掉九成，眼睛只看到「唰一下就到了」。拉长之后起手慢下来，
/// 才看得出是从侧边推出来、从上面落下来的。再长（1.2 以上）尾巴会拖得发闷，
/// 玩家会以为启动器卡住。
pub const INTRO_SECS: f32 = 0.9;

/// 启动入场这一刻的进度：0 = 还在起点，1 = 到位，None = 早就演完了。
///
/// 播完就把时间戳抹掉：之后每帧都返回 None，调用方直接走普通画法，
/// 不再为了一次性动画反复算补间。
pub fn intro_progress(slot: &mut Option<Clock>, animate: bool, ctx: &egui::Context) -> Option<f32> {
    if !animate {
        *slot = None;
        return None;
    }
    let elapsed = slot.as_mut()?.tick(ctx);
    if elapsed >= INTRO_SECS {
        *slot = None;
        return None;
    }
    ctx.request_repaint();
    Some((elapsed / INTRO_SECS).clamp(0.0, 1.0))
}

/// 入场位移：从 `from` 处滑到原位。
///
/// 三次缓出，和页头横移同一支曲线 —— 起步快、尾巴慢慢收，落位那一下不会
/// 像被按了暂停。
pub fn intro_offset(progress: f32, from: Vec2) -> Vec2 {
    let t = progress.clamp(0.0, 1.0);
    let rest = 1.0 - t;
    from * (rest * rest * rest)
}

/// 把一块内容画成「从 `from` 处滑到位」：`progress` 为 None 时就是普通画法。
///
/// 位移交给 `with_visual_transform`：只挪画出来的东西，点击区域留在原位。
/// 入场只演开头那一下，这段时间里点不到正在飞的那一块，比让点击区跟着飞更不容易出错。
pub fn intro_slide<R>(
    ui: &mut Ui,
    progress: Option<f32>,
    from: Vec2,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    let Some(progress) = progress else {
        return add(ui);
    };
    let shift = egui::emath::TSTransform::from_translation(intro_offset(progress, from));
    ui.with_visual_transform(shift, add).inner
}

// ---- 侧栏过渡（宽度 + 文字） ----

/// 侧栏一次宽度变化过渡的时长（秒）。
///
/// 主界面导航（146）、实例管理页左栏（178）、账户页左栏（178）之间来回来去
/// 都用它：只是栏宽与栏里的字换了一下，不是整块页面换掉，用中档刚好。
pub const NAV_WIDTH_SECS: f32 = MID_SECS;

/// 侧栏宽度这一刻该是多少：`progress` 为 0 时是 `from`，为 1 时是 `to`。
///
/// 三次缓出，和 `intro_offset` 同一支曲线：起步快、尾巴慢慢收，落位那一下
/// 不会像被按了暂停。两头都精确落在给定值上，不会差出零点几像素。
pub fn nav_width_at(progress: f32, from: f32, to: f32) -> f32 {
    from + (to - from) * nav_content_alpha(progress)
}

/// 侧栏内容这一刻的可见程度：0 = 完全看不见，1 = 完全可见。
///
/// 和栏宽共用同一条三次缓出曲线 —— 文字是跟着栏一起「长」出来的，
/// 不是栏已经长完、字还停在半透明。
pub fn nav_content_alpha(progress: f32) -> f32 {
    let t = progress.clamp(0.0, 1.0);
    let rest = 1.0 - t;
    1.0 - rest * rest * rest
}

/// 侧栏一帧的形态：栏宽与内容的不透明度。
///
/// 主界面导航、实例管理页左栏、账户页左栏都按这一对量来画：底板始终实心，
/// 只有栏宽在变、上面的字与控件按 `content_alpha` 淡入或淡出。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NavShape {
    /// 这一帧左栏该用多宽。
    pub width: f32,
    /// 这一帧左栏内容该用多大不透明度：0 = 完全看不见，1 = 完全可见。
    pub content_alpha: f32,
}

impl NavShape {
    /// 按字面构造一个形态。
    pub const fn new(width: f32, content_alpha: f32) -> Self {
        Self {
            width,
            content_alpha,
        }
    }

    /// 从自己走向 `to`，`progress` 是 0 到 1 的原始进度（内部按同一条三次缓出插值）。
    fn towards(self, to: Self, progress: f32) -> Self {
        let eased = nav_content_alpha(progress);
        Self {
            width: nav_width_at(progress, self.width, to.width),
            content_alpha: self.content_alpha
                + (to.content_alpha - self.content_alpha) * eased,
        }
    }
}

/// 侧栏的一条「宽度 + 内容不透明度」过渡：从 `from` 形态平滑走到 `to` 形态。
///
/// 所有左栏共用这一套机制 —— 同一个 [`Clock`]、同一条三次缓出（[`nav_content_alpha`]）、
/// 同一个时长 [`NAV_WIDTH_SECS`]，宽度与文字的不透明度共用同一条进度，演完的时刻
/// 必然相同，不会一个结束了另一个还在变。
///
/// 默认停在站定态（`slot` 为空）；起跑用 [`Self::starting`] 或 [`Self::start`]，
/// 演完自动清槽、之后每帧直接给终态。动画关掉时必须一帧到位、不能停在半宽或
/// 半透明的中间态：`shape` 直接给终态并顺手把槽清了，免得再打开动画时从旧进度接着走。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NavTween {
    slot: Option<Clock>,
    from: NavShape,
    to: NavShape,
}

impl NavTween {
    /// 停在 `shape`，不播过渡。
    pub const fn settled(shape: NavShape) -> Self {
        Self {
            slot: None,
            from: shape,
            to: shape,
        }
    }

    /// 刚起跑：从 `from` 走向 `to`，第一帧 `shape` 会从 `from` 起步。
    pub const fn starting(from: NavShape, to: NavShape) -> Self {
        Self {
            slot: Some(Clock {
                elapsed: 0.0,
                started: false,
            }),
            from,
            to,
        }
    }

    /// 重新起跑：从 `from` 走向 `to`。
    pub fn start(&mut self, from: NavShape, to: NavShape) {
        *self = Self::starting(from, to);
    }

    /// 推进一帧，返回这一帧的形态。
    ///
    /// 槽是空的（还没起跑，或早就演完）就直接给终态；动画关着时同样给终态、
    /// 清掉槽。演到 [`NAV_WIDTH_SECS`] 也清槽并精确落在 `to` 上。
    pub fn shape(&mut self, animate: bool, ctx: &egui::Context) -> NavShape {
        if !animate {
            self.slot = None;
            return self.to;
        }
        let Some(elapsed) = self.slot.as_mut().map(|clock| clock.tick(ctx)) else {
            return self.to;
        };
        if elapsed >= NAV_WIDTH_SECS {
            self.slot = None;
            return self.to;
        }
        ctx.request_repaint();
        let progress = (elapsed / NAV_WIDTH_SECS).clamp(0.0, 1.0);
        self.from.towards(self.to, progress)
    }

    /// 是否还在过渡途中（起跑后、演完前）。
    pub fn running(&self) -> bool {
        self.slot.is_some()
    }

    /// 此刻的形态，不推进时钟。
    ///
    /// 中途被打断时用它接住当前宽度（比如管理页左栏刚长到一半就被叫回），
    /// 而不是从终态宽度重新起跑；已经站定时就是 `to`。
    pub fn current(&self) -> NavShape {
        let elapsed = self.slot.map_or(NAV_WIDTH_SECS, |clock| clock.elapsed());
        let progress = (elapsed / NAV_WIDTH_SECS).clamp(0.0, 1.0);
        self.from.towards(self.to, progress)
    }

    /// 测试用：直接摆到过渡走了 `secs` 秒的那一刻。
    #[cfg(test)]
    pub fn at(from: NavShape, to: NavShape, secs: f32) -> Self {
        Self {
            slot: Some(Clock::at(secs)),
            from,
            to,
        }
    }
}

/// 导航栏一级 ⇄ 二级目录换层时，旧的一层这一刻还剩多少不透明度。
///
/// 换层不再左右推：宽度不变，改成旧的一层先淡出、新的一层再淡入。
/// 全程仍是一拍 [`MID_SECS`]：前半程旧层 1 → 0，后半程旧层不再画。
pub fn nav_swap_out(progress: f32) -> f32 {
    let t = (progress.clamp(0.0, 1.0) * 2.0).min(1.0);
    1.0 - nav_content_alpha(t)
}

/// 导航栏换层时，新的一层这一刻显出多少：前半程不画，后半程淡入到 1。
///
/// 与 [`nav_swap_out`] 前后错开、不重叠：任意时刻两层里至多一层看得见，
/// 不会出现两行字叠在同一处。
pub fn nav_swap_in(progress: f32) -> f32 {
    let t = (progress.clamp(0.0, 1.0) * 2.0 - 1.0).max(0.0);
    nav_content_alpha(t)
}

/// 换层时这一层（一级 / 二级）这一刻的不透明度。
pub fn nav_layer_alpha(level_two: bool, progress: f32) -> f32 {
    if level_two {
        nav_swap_in(progress)
    } else {
        nav_swap_out(progress)
    }
}

// ---- 弹窗弹出 ----

/// 弹窗「弹出来」时从多大开始长（1.0 就是原尺寸）。
///
/// 再小一点就看着像「从远处飞过来」，不是「从这里弹出来」；
/// 0.86 大约是缩一圈，四边同时收进去，中心不动。
pub const DIALOG_POP_FROM: f32 = 0.86;

/// 弹出的时长（秒）。比换页短：这是一张要人读的卡片，不是页面切换。
pub const DIALOG_POP_SECS: f32 = MID_SECS;

/// 弹出用的缓动：先冲过一点再回落，看着像「蹦」出来而不是「长」出来。
fn ease_out_back(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    const C1: f32 = 1.701_58;
    const C3: f32 = C1 + 1.0;
    1.0 + C3 * (t - 1.0).powi(3) + C1 * (t - 1.0).powi(2)
}

/// 弹出进度 `progress`（0..=1）这一刻的缩放。
///
/// 从 [`DIALOG_POP_FROM`] 长到 1.0，中间略微过冲 —— 那一点点过冲是「弹」
/// 和「淡入」的区别。1.0 收在正正好好的原尺寸上，不会停在放大状态。
pub fn dialog_pop_scale(progress: f32) -> f32 {
    DIALOG_POP_FROM + (1.0 - DIALOG_POP_FROM) * ease_out_back(progress)
}

/// 每帧算一次弹出缩放。返回 `None` 表示这一帧什么都不用做：动画关掉了，
/// 或者这一轮早就演完了。
///
/// 计时从第一次调用开始，而不是从「决定弹窗」那刻起：弹窗要先抓一张糊底、
/// 等下一帧才画得出来，从别处起算的话动画会在还没画出来时就播完了。
///
/// 「演完了」得记在槽里（`Some(None)`），不能拿「槽是空的」来表示：
/// 启动弹窗要活好几秒，清空之后下一帧再进来就等于重新开始计时 ——
/// 于是每 0.20 秒弹一轮，没完没了。
pub fn dialog_pop(
    slot: &mut Option<Option<Clock>>,
    animate: bool,
    ctx: &egui::Context,
) -> Option<f32> {
    if !animate {
        *slot = Some(None);
        return None;
    }
    // 第一次问就当场起跑；早演完了的安静地留在原尺寸，别再从头来一遍。
    let clock = slot.get_or_insert_with(|| Some(Clock::new())).as_mut()?;
    let progress = clock.tick(ctx) / DIALOG_POP_SECS;
    if progress >= 1.0 {
        *slot = Some(None);
        return None;
    }
    // 动画期间要每帧都来，否则它就成了几帧一跳的幻灯片。
    ctx.request_repaint();
    Some(dialog_pop_scale(progress))
}

/// 把这一帧已经画在 `layer` 上的东西，绕 `center` 缩放到 `scale`。
///
/// 缩放只作用在已经画出来的图形上，不动输入：卡片收进来的那几帧仍然能点，
/// 只是位置错了零点几像素。用 `after_rounding` 那一版，收在 1.0 时不会因为
/// 取整差一个像素而抖一下。`scale` 到 1.0 就直接返回，省掉一次整层遍历。
pub fn pop_layer(ctx: &egui::Context, layer: egui::LayerId, center: Pos2, scale: f32) {
    if scale >= 1.0 {
        return;
    }
    ctx.transform_layer_shapes_after_rounding(
        layer,
        egui::emath::TSTransform::new(center.to_vec2() * (1.0 - scale), scale),
    );
}

/// 弹窗入场这一刻要用的两件事：卡片缩放、糊底浓度。
pub struct DialogIn {
    /// 卡片这一帧的缩放（1.0 = 已经到位）。
    pub scale: f32,
    /// 糊底这一帧的不透明度（1.0 = 完全糊住）。
    pub veil: f32,
}

/// 从卡片第一次画出来的那一帧开始算的入场进度。
///
/// 和 [`dialog_pop`] 是同一支曲线，只是多回一个「糊底该多浓」：
/// 糊底跟着卡片一起浮上来，比「先糊一下再弹卡片」自然得多。
/// 返回 `None` 表示这一帧什么都不用做（动画关着，或者早演完了）。
pub fn pop_in(
    slot: &mut Option<Option<Clock>>,
    animate: bool,
    ctx: &egui::Context,
) -> Option<DialogIn> {
    let scale = dialog_pop(slot, animate, ctx)?;
    let progress = (scale - DIALOG_POP_FROM) / (1.0 - DIALOG_POP_FROM);
    Some(DialogIn {
        scale,
        veil: progress.clamp(0.0, 1.0),
    })
}

/// 弹窗里翻一页要滑多久（秒）。
///
/// 比弹出长：滑的是整页内容，太快就只剩「闪了一下」。
pub const STEP_SLIDE_SECS: f32 = MID_SECS;

/// 翻页时新旧两页各滑多远（逻辑像素）。
///
/// 比卡片本身窄一点：滑出去的那页要能看出是「退到一边」，
/// 又不至于整张飞出卡片外面。
pub const STEP_SLIDE_PX: f32 = 44.0;

/// 一页此刻该画在哪儿、有多实。
pub struct StepSlide {
    /// 相对原位横向偏移（正数 = 偏右）。
    pub dx: f32,
    /// 不透明度（0 = 看不见，1 = 完全实）。
    pub alpha: f32,
}

/// 翻页这一帧的进度与方向：`(0 = 刚从边上进来, 1 = 完全就位, 是不是往后翻)`。
///
/// 方向由「从第几页来」决定，不用另外传：往后翻（下一步）是左 → 右，
/// 往前翻（上一步）是右 → 左。
pub fn step_slide(
    mark: &mut Option<(usize, usize, Clock)>,
    to: usize,
    animate: bool,
    ctx: &egui::Context,
) -> Option<(f32, bool)> {
    if !animate {
        *mark = None;
        return None;
    }
    match *mark {
        // 同一个方向上接着走：算这一帧的进度。
        Some((from, seen, mut clock)) if seen == to => {
            let elapsed = clock.tick(ctx);
            *mark = Some((from, seen, clock));
            if elapsed >= STEP_SLIDE_SECS {
                // 演完了就安静下来，但**不抹掉槽**：抹了之后下次翻页就不知道
                // 自己是从哪一页来的，方向也就丢了（往回翻会当成第一次）。
                return None;
            }
            ctx.request_repaint();
            Some(((elapsed / STEP_SLIDE_SECS).clamp(0.0, 1.0), to > from))
        }
        // 换了一页：从上一页起步，重新计一次。
        _ => {
            let from = match *mark {
                Some((_, seen, _)) => seen,
                None => to,
            };
            // 就算这一帧不动，也要把「现在停在哪一页」记下来。
            // 早先这里 `from == to` 时清空槽，结果第一次翻页永远拿不到
            // 上一页（mark 空着，from 只能等于 to），动画一次都播不出来。
            *mark = Some((from, to, Clock::new()));
            if from == to {
                return None;
            }
            ctx.request_repaint();
            Some((0.0, to > from))
        }
    }
}

/// 翻页动画里，正被换进来的那一页此刻的样子。
///
/// 旧页不跟着退：卡片本身不动，只让新的一页从边上滑进来 ——
/// 两页同时画会让两份控件叠在一起抢点击，不值当。
pub fn step_enter(progress: f32, forward: bool) -> StepSlide {
    let t = progress.clamp(0.0, 1.0);
    let eased = 1.0 - (1.0 - t) * (1.0 - t) * (1.0 - t);
    let rest = 1.0 - eased;
    let dx = if forward {
        -STEP_SLIDE_PX * rest
    } else {
        STEP_SLIDE_PX * rest
    };
    StepSlide { dx, alpha: t }
}

// ---- 列表逐行进场 ----
//
// 版本列表、下载版本、资源下载三个列表共用这一套：每行按序号排队淡入，
// 并从下方轻轻升到位。三处各写一遍的话，时长和曲线迟早会走散。

/// 单行进场的时长（秒）。
///
/// 比换页淡入长一点点：这一版行要实实在在从下方滑到位，时间太短就只剩
/// 「闪一下就没了」，看不出它升上来。拖到半秒又会显钝。
pub const ROW_REVEAL_SECS: f32 = SLOW_SECS;

/// 相邻两行进场之间错开的时间（秒）。
///
/// 0.04 秒约两三帧：眼睛能明确看出「一个接一个」，又不会把十几行的
/// 出场时间拉得太长（十行约 0.66 秒，二十行约 1.06 秒）。
pub const ROW_REVEAL_STAGGER: f32 = 0.04;

/// 错峰排到第几行就不再往后推。
///
/// 再往后堆，列表底部的行要等太久；超过这个序号的行共用一个起始时刻，
/// 等于「一起进场」——那时候它们大多还在滚动区外面，本来也看不见。
pub const ROW_REVEAL_STAGGER_CAP: usize = 12;

/// 单行进场时从下方多少像素处开始。
///
/// 比换页的 14px 大一点：行是整张卡片，步子小了看起来只是「抖了一下」；
/// 16px 差不多是卡片高度的五分之一，抬眼的余光就能看见它在动。
pub const ROW_REVEAL_RISE_PX: f32 = 16.0;

/// 一整批行全部进场完毕需要多久（秒）。
pub fn row_reveal_total() -> f32 {
    ROW_REVEAL_SECS + ROW_REVEAL_STAGGER * ROW_REVEAL_STAGGER_CAP as f32
}

/// 第 index 行此刻的进场进度：0 = 还没出来，1 = 完全就位。
///
/// 返回 None 表示这一行早就进场完了，调用方走最普通的画法——这条捷径
/// 很重要：稳态下每帧都算一遍补间，长列表会白白烧掉绘制预算。
pub fn row_reveal_at(index: usize, elapsed: f32) -> Option<f32> {
    let stagger = ROW_REVEAL_STAGGER * index.min(ROW_REVEAL_STAGGER_CAP) as f32;
    let local = (elapsed - stagger) / ROW_REVEAL_SECS;
    if local >= 1.0 {
        return None;
    }
    Some(local.clamp(0.0, 1.0))
}

/// 进场曲线：从下方 `ROW_REVEAL_RISE_PX` 处升到原位。
///
/// 三次缓出——起步快、越接近落点越慢，最后几乎贴着原位滑进去。
/// 用线性的话行会匀速往上推、到位那一下嘎然而止，像被按了暂停。
pub fn row_reveal_rise(progress: f32) -> f32 {
    let t = progress.clamp(0.0, 1.0);
    let rest = 1.0 - t;
    ROW_REVEAL_RISE_PX * rest * rest * rest
}

/// 读一批行进场已经播了多久；播完（或动画关着）返回 None 并清掉时间戳。
///
/// 时间戳存在调用方的 State 里，这里只负责推进和收尾：`ctx` 用来
/// 在播放途中把下一帧叫醒，不然 egui 会睡过去、动画卡在中间。
///
/// `delay` 是整批行起步前的等待。还没到点时返回 0 而不是 None：None 的
/// 意思是「不用动画」，那会让整批行当场跳到终点、提前露出来；返回 0 则
/// 让它们停在起点（透明、微微下沉），位置照占，版面不会跳。
pub fn row_reveal_elapsed(
    slot: &mut Option<Clock>,
    animate: bool,
    ctx: &egui::Context,
    delay: f32,
) -> Option<f32> {
    if !animate {
        *slot = None;
        return None;
    }
    let elapsed = slot.as_mut()?.tick(ctx) - delay;
    if elapsed < 0.0 {
        ctx.request_repaint();
        return Some(0.0);
    }
    if elapsed >= row_reveal_total() {
        *slot = None;
        return None;
    }
    ctx.request_repaint();
    Some(elapsed)
}

/// 画一行会进场的列表项：`elapsed` 为 None 时就是普通画法。
///
/// 位移交给 `with_visual_transform`（只挪画出来的东西，点击区域不动），
/// 透明度交给 `set_opacity`。裁剪范围不动：滚动区底边该削就削，
/// 硬撑开裁剪会让行画到列表外面去，压住下面的详情卡片。
pub fn reveal_row<R>(
    ui: &mut egui::Ui,
    index: usize,
    elapsed: Option<f32>,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    let Some(progress) = elapsed.and_then(|elapsed| row_reveal_at(index, elapsed)) else {
        return add(ui);
    };
    let shift =
        egui::emath::TSTransform::from_translation(egui::vec2(0.0, row_reveal_rise(progress)));
    ui.scope(|ui| {
        ui.set_opacity(progress);
        ui.with_visual_transform(shift, add).inner
    })
    .inner
}

// ---- 滚动区上下沿的淡入淡出 ----
//
// 列表能滚的时候，被切断的行在边缘是「一刀齐」的：上面那行只剩半截字，
// 下面那行突然没了，看起来像内容漏出去了。两头各蒙一层底色渐变，滚出来
// 的那半截就是淡着出现、淡着消失，边界自然消失了。

/// 上下沿渐变各占多高（逻辑像素）。
///
/// 约一行卡片的三分之一：再窄了看不出过渡，再宽会吃掉半行内容。
pub const SCROLL_FADE_PX: f32 = 26.0;

/// 上、下沿遮罩此刻的不透明度（0 = 完全透明，1 = 完全被底色盖住）。
///
/// `overflow` 是可滚动的总距离，`offset` 是已经滚了多少：
/// 顶到最上面时上沿不该有遮罩（那里是列表真正的开头），
/// 滚到最底下时下沿同理。两端各用一个宽度 `SCROLL_FADE_PX` 的过渡，
/// 中间就是实心的——不这样，滚到一半时两头会一起蒙着，看着像整列发灰。
pub fn scroll_fade_alphas(overflow: f32, offset: f32) -> (f32, f32) {
    if overflow <= 0.5 {
        return (0.0, 0.0);
    }
    let top = (offset / SCROLL_FADE_PX).clamp(0.0, 1.0);
    let bottom = ((overflow - offset) / SCROLL_FADE_PX).clamp(0.0, 1.0);
    (top, bottom)
}

/// 给滚动区补上两头的渐隐：`show` 完之后调一次，画在内容上面。
///
/// 内容没超出、压根滚不动时什么都不画——静态列表本来就完整，蒙一层
/// 底色只会让它看起来没加载完。
pub fn fade_scrolled<R>(ui: &egui::Ui, out: &egui::containers::scroll_area::ScrollAreaOutput<R>) {
    let rect = out.inner_rect;
    if !rect.is_positive() {
        return;
    }
    let overflow = out.content_size.y - rect.height();
    let (top, bottom) = scroll_fade_alphas(overflow, out.state.clamped_offset().y);
    if top <= 0.0 && bottom <= 0.0 {
        return;
    }
    let painter = ui.painter_at(rect);
    let band = SCROLL_FADE_PX.min(rect.height() / 2.0);
    // 实色永远压在「被切断的那条边」上，往列表中间逐渐散开：
    // 上沿是上实下透明，下沿是上透明下实——方向反了的话，压在最边上那行
    // 反而最清楚，看起来就像内容是从边上漏出去的。
    if top > 0.0 {
        let band = Rect::from_min_max(rect.left_top(), egui::pos2(rect.right(), rect.top() + band));
        painter.add(gradient_band(band, true, bg_bottom_faded(top)));
    }
    if bottom > 0.0 {
        let band = Rect::from_min_max(
            egui::pos2(rect.left(), rect.bottom() - band),
            rect.right_bottom(),
        );
        painter.add(gradient_band(band, false, bg_bottom_faded(bottom)));
    }
}

/// 一条竖向渐变：`solid_at_top` 为真时上边是实色、往下散成透明，为假时反过来。
///
/// 用一个四顶点的网格画：上下两排顶点各给一个颜色，GPU 自己插值。
/// 底色是预乘透明的，插到全透明那一端自然就「散开」了，不会出灰边。
fn gradient_band(rect: Rect, solid_at_top: bool, solid: Color32) -> egui::Shape {
    let clear = Color32::TRANSPARENT;
    let (top_color, bottom_color) = if solid_at_top {
        (solid, clear)
    } else {
        (clear, solid)
    };
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(rect.left_top(), top_color);
    mesh.colored_vertex(rect.right_top(), top_color);
    mesh.colored_vertex(rect.right_bottom(), bottom_color);
    mesh.colored_vertex(rect.left_bottom(), bottom_color);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    egui::Shape::mesh(mesh)
}

/// 让滚动条长到内容右边那条留白里，而不是压在卡片上。
///
/// egui 的浮动条子拿内容右沿当基准往**左**长：默认一悬停就横在卡片最右那
/// 一枚开关上。这里把条子的基准整体往外推（`bar_outer_margin` 取负），再把
/// 画笔的裁剪跟着放宽一条 —— 条子于是落在卡片外面、从右沿往外长，卡片一个
/// 像素都不让，页头、翻页键的右端也还是原来那条线。
///
/// 借的是中央面板自己那点内边距，所以只给「卡片铺满整行」的列表用。
pub fn scroll_outside(ui: &mut Ui) {
    let bar = ui.spacing().scroll.bar_width;
    // 条子最宽时离内容右沿留两像素当呼吸，其余就是它伸出去的那一条。
    //
    // 只推基准、不放宽画笔：实测这一版的画笔本来就够宽，
    // 多放宽的那一下在屏幕上看不出差别，还平白把裁剪框弄脏了。
    let outside = bar + 2.0;
    ui.spacing_mut().scroll.bar_outer_margin = -outside;
}

/// 页头从上面落到位子上要多久。
///
/// 比列表的逐行进场短一点：页头只有一层，拖长了会显得整页都慢半拍。
pub const HEAD_DROP_SECS: f32 = MID_SECS;

/// 页头起步时停在目标位置上方多少像素。
///
/// 只挪这么点：页头是「落下来」而不是「从屏幕外掉进来」，步子大了
/// 反而像页面在抖。
pub const CARD_DROP_PX: f32 = 20.0;

/// 页头整套动画的总时长。
///
/// 过了这个点，时间戳就该收掉了——再留着也只是白占一个字段。
pub const HEAD_TOTAL_SECS: f32 = HEAD_DROP_SECS;

/// 列表要等页头落位之后才开始出现，末尾再留一点余量。
///
/// 写成算式而不是直接填数字：以后调快慢时不用回来手算第二遍。
pub const ROW_REVEAL_DELAY: f32 = HEAD_TOTAL_SECS + 0.03;

/// 读一次「页头动画已经跑了多久」（秒）；播完（或动画关着）返回 None。
pub fn head_elapsed(slot: &mut Option<Clock>, animate: bool, ctx: &egui::Context) -> Option<f32> {
    if !animate {
        *slot = None;
        return None;
    }
    let elapsed = slot.as_mut()?.tick(ctx) / slowmo();
    if elapsed >= HEAD_TOTAL_SECS {
        *slot = None;
        return None;
    }
    ctx.request_repaint();
    Some(elapsed)
}

/// 调试用：`AICRAFT_SLOWMO=<倍数>` 把页头落位和悬停过渡按倍数放慢。
///
/// 落位只有 0.20 秒、悬停只有 0.12 秒，截图脚本来不及抓到中间那几帧。
/// 放慢只影响这两条时间轴，不动任何尺寸和曲线，所以慢放看到的形状
/// 就是正常速度看到的形状。
fn slowmo() -> f32 {
    static FACTOR: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *FACTOR.get_or_init(|| {
        std::env::var("AICRAFT_SLOWMO")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|f| *f > 0.0)
            .unwrap_or(1.0)
    })
}

/// 把「已经跑了多久」折成页头落位的进度（0 = 起点，1 = 到位）。
///
/// 动画关着时给 None，调用方照常画在最终位置上。
pub fn drop_progress(elapsed: Option<f32>) -> Option<f32> {
    let elapsed = elapsed?;
    Some((elapsed / HEAD_DROP_SECS).clamp(0.0, 1.0))
}

/// 页头这一刻还停在最终位置上方多少像素（正数 = 在上头）。
///
/// 匀速：每帧挪的距离一样，看着才是「往下滑」而不是「往下砸」。
pub fn card_drop_offset(progress: f32) -> f32 {
    let t = progress.clamp(0.0, 1.0);
    CARD_DROP_PX * (1.0 - t)
}

/// 把这一段画成「从上面落下来」：`progress` 为 None 时就是普通画法。
///
/// 位移交给 `with_visual_transform`：它记下这一段画了哪些图形，跑完再把
/// 整段一起平移。所以卡片底和里面的字共用**同一个位移**，字看上去就是
/// 写在卡上的——一级一级各有各的起步点的话，字会在卡底上自己滑。
///
/// 上沿的裁剪范围临时放宽一点，否则往下走的那几帧，卡片顶边会被面板边
/// 裁掉一条。
fn with_drop<R>(
    ui: &mut egui::Ui,
    progress: Option<f32>,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    let Some(progress) = progress else {
        return add(ui);
    };
    let offset = card_drop_offset(progress);
    if offset <= 0.0 {
        return add(ui);
    }
    ui.scope(|ui| {
        let clip = ui.clip_rect();
        ui.set_clip_rect(egui::Rect::from_min_max(
            egui::pos2(clip.min.x, clip.min.y - CARD_DROP_PX - 2.0),
            clip.max,
        ));
        let shift = egui::emath::TSTransform::from_translation(egui::vec2(0.0, -offset));
        ui.with_visual_transform(shift, add).inner
    })
    .inner
}

/// 页头文字落下来（这一页的页头没有包卡片）。
pub fn title_drop<R>(
    ui: &mut egui::Ui,
    progress: Option<f32>,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    with_drop(ui, progress, add)
}

/// 整张页头卡片落下来：卡片底和里面的字一起吃这一个位移。
///
/// 宽度也由这里替调用方定好（`available_width()`），调用方只管往里画。
pub fn card_drop<R>(
    ui: &mut egui::Ui,
    progress: Option<f32>,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    with_drop(ui, progress, |ui| {
        card()
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                add(ui)
            })
            .inner
    })
}

/// 单张卡「冒出来」要多久（秒）。
///
/// 比页头落位再短一截：它是在已经画好的页面里补上来的一小块，不是整页的开场，
/// 拖长了会让人以为整页还在加载。
pub const CARD_IN_SECS: f32 = MID_SECS;

/// 单张卡冒出来时从下方多少像素处起步。
///
/// 步子比页头小：它就在页头底下不远，走太远会像是从列表外面飞进来的。
pub const CARD_IN_PX: f32 = 12.0;

/// 读一次「这张卡进场跑到哪儿了」，直接给进度（0 = 起点，1 = 到位）。
///
/// 播完（或动画关着）返回 None 并清掉时间戳，调用方照常画在最终位置上。
/// 和 `head_elapsed` 分开是因为时间轴不同：页头那套按页算，这张卡按
/// 「它自己什么时候出现的」算，同一页里可能出现好几次。
pub fn card_in_progress(
    slot: &mut Option<Clock>,
    animate: bool,
    ctx: &egui::Context,
) -> Option<f32> {
    if !animate {
        *slot = None;
        return None;
    }
    let elapsed = slot.as_mut()?.tick(ctx) / slowmo();
    if elapsed >= CARD_IN_SECS {
        *slot = None;
        return None;
    }
    ctx.request_repaint();
    Some((elapsed / CARD_IN_SECS).clamp(0.0, 1.0))
}

/// 这一刻还停在最终位置下方多少像素（正数 = 还在下头）。匀速，和页头同一条手感。
pub fn card_in_offset(progress: f32) -> f32 {
    CARD_IN_PX * (1.0 - progress.clamp(0.0, 1.0))
}

/// 把这一段画成「刚从下面冒上来」：往上挪一点、同时淡入。
///
/// 和 `with_drop` 的差别是**裁剪框自己收**：这张卡长在列表里，起步时下沿
/// 多出来的那一截本来就该被列表下沿吃掉。变换会把裁剪框一起挪下去，
/// 所以先把下沿收掉一个步子的距离，挪完正好回到列表原来的边界。
pub fn card_in<R>(
    ui: &mut egui::Ui,
    progress: Option<f32>,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    let Some(progress) = progress else {
        return add(ui);
    };
    let t = progress.clamp(0.0, 1.0);
    let offset = card_in_offset(t);
    ui.scope(|ui| {
        // 透明度交给这一层：卡片底和卡上的字一起从壁纸里浮出来，
        // 起步那一帧完全看不见，所以下沿多出来一截也不会露出硬边。
        ui.set_opacity(t);
        if offset <= 0.0 {
            add(ui)
        } else {
            // `ClippedShape::transform` 同时改图形和它的裁剪框，位移会把下沿
            // 一起带下去；先把下沿收掉同一个距离，挪完刚好回到列表原来的边界。
            // 收的是这一刻的 offset 而不是整步子：卡片已经走了一大半时只收剩下那一截，
            // 贴着列表底边的那张卡也不会被多切掉一块。
            let clip = ui.clip_rect();
            let mut tight = clip;
            tight.max.y = (clip.max.y - offset).max(clip.min.y);
            ui.set_clip_rect(tight);
            let shift = egui::emath::TSTransform::from_translation(egui::vec2(0.0, offset));
            ui.with_visual_transform(shift, add).inner
        }
    })
    .inner
}

/// 画账户页左边那一条（返回按钮 + 四个页签），返回它占的矩形。
///
/// 和 `egui::Panel::left` 的区别只有一个：这一条自己不占整块面板，而是由
/// 账户页在 `horizontal_top` 里按这一帧的宽度（[`NavShape::width`]）先占出一条，
/// 这里只在占好的矩形里铺底板、画内容 —— 宽度过渡时每帧换一个矩形，右边的
/// 正文跟着重新排版。
///
/// 底板始终按 `bounds` 实心铺满（不受 `content_alpha` 影响）：进页、退场时
/// 淡的只是返回按钮、账号行与页签，和实例管理页左栏是同一种观感。
/// 底板画完再给子 `Ui` 乘 `content_alpha`，`set_opacity` 一族只乘颜色、
/// 不改 enabled／sense，所以淡入淡出期间照样点得到。
pub fn account_page_nav<R>(
    ui: &mut Ui,
    bounds: Rect,
    content_alpha: f32,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    let visible = bounds.intersect(ui.clip_rect());
    // 底板先画、且不乘 content_alpha：淡的只是字与控件。
    let painter = ui.painter().with_clip_rect(visible);
    painter.rect_filled(bounds, 0.0, panel());

    let mut nav = ui.new_child(
        egui::UiBuilder::new()
            .id_salt("account-nav")
            .max_rect(bounds.shrink2(Vec2::new(12.0, 14.0)))
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    nav.set_clip_rect(visible);
    if content_alpha <= 0.0 {
        nav.set_invisible();
    } else {
        nav.multiply_opacity(content_alpha);
    }
    add(&mut nav)
}

/// 画导航栏的一层（一级那六项，或某套二级目录），返回它占的矩形。
///
/// 两层都占同一块 `home`，不再左右错开：靠 [`nav_layer_alpha`] 让旧的一层
/// 在前半程淡出、新的一层在后半程淡入，任意时刻至多一层看得见。
/// 完全不透明之前这一层照常接点击（`multiply_opacity` 只乘颜色）；
/// 不透明度为 0 的那一层直接设成不可见，既画不出来也点不到。
pub fn nav_layer<R>(
    ui: &mut Ui,
    home: Rect,
    level_two: bool,
    progress: f32,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> (Rect, R) {
    let alpha = nav_layer_alpha(level_two, progress);
    // 用 `new_child` 而不是 `scope_builder`：后者会把这一层的包围盒
    // 记进外层 `Ui` 的 `min_rect`。这里只要画，不要占位；
    // 占位由调用方在两层都画完后按没挪过的 `home` 统一走一次。
    let mut layer = ui.new_child(egui::UiBuilder::new().max_rect(home));
    if alpha <= 0.0 {
        layer.set_invisible();
    } else {
        layer.multiply_opacity(alpha);
    }
    let out = add_contents(&mut layer);
    let inner = layer.min_rect();

    (inner, out)
}

/// 导航项：一枚图标 + 一行文字。
///
/// 图标轴心固定在左边距 14 加半径 9 的位置；文字居中在「图标右侧剩下的
/// 那一块」里 —— 标签有长有短（主页 / 版本管理），顶格排会让短的缩在左边、
/// 长的一路顶到右边，看着像两套缩进。
///
/// 选中那块浅绿底同样交给 [`NavHighlight`] 统一挪，这里只负责字与图标。
pub fn nav_item_glyph(ui: &mut Ui, glyph: NavGlyph, text: &str, selected: bool) -> Response {
    /// 图标边长。18 比文字（13）略高，配 34px 的行高刚好。
    const GLYPH: f32 = 18.0;
    /// 图标与文字之间的最小空隙。
    const GAP: f32 = 9.0;
    /// 图标轴心（相对内容区左沿）：左边距 14 + 半径 9。
    const ICON_AXIS: f32 = 23.0;
    /// 文字中线往左让出的距离。
    ///
    /// 图标占掉左侧之后，右边剩的那块比视觉重心偏右，纯居中会让整列字
    /// 看着往右飘。往左收一点，字就贴着图标站住了。
    const TEXT_BIAS: f32 = 9.0;

    let (rect, response, color) = nav_row(ui, 34.0, selected);
    let icon_center = Pos2::new(rect.left() + ICON_AXIS, rect.center().y);
    nav_glyph(ui.painter(), icon_center, GLYPH, glyph, color);

    let text_left = icon_center.x + GLYPH / 2.0 + GAP;
    let text_center_x = (text_left + rect.right()) * 0.5 - TEXT_BIAS;
    let galley = ui.painter().layout_no_wrap(
        text.to_owned(),
        FontId::new(13.0, egui::FontFamily::Proportional),
        color,
    );
    ui.painter().galley(
        Pos2::new(
            text_center_x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        color,
    );

    hand(response)
}

/// 侧边栏的六枚图标。
///
/// 全部按一张 24×24 的方格设计，再用 [`nav_glyph`] 缩放到实际尺寸 ——
/// 坐标可以照着手绘稿抄，改形状时也不必关心将来画多大。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum NavGlyph {
    Home,
    Versions,
    Resources,
    Settings,
    Personalize,
    More,
    /// 垃圾桶：删掉这一份。
    Trash,
}

/// 在 `center` 处描一枚 `size` 见方的导航图标。
///
/// 用 `Painter` 画线而不是贴图片：图标只有十来条折线，几十字节的代码就够，
/// 而一张 PNG 要跟着分辨率准备两套、还得操心缩放糊不糊。
///
/// 线宽随尺寸等比缩放（设计格里是 1.65），顶点各补一个圆帽 —— `epaint` 的
/// 折线是方头方角的，不补帽子在拐弯和收笔处会露出缺口。
pub fn nav_glyph(painter: &Painter, center: Pos2, size: f32, glyph: NavGlyph, color: Color32) {
    /// 设计格的边长。
    const GRID: f32 = 24.0;
    /// 线宽（设计格单位）。
    const W: f32 = 1.65;

    let scale = size / GRID;
    let stroke = Stroke::new(W * scale, color);
    let pen = GlyphPen {
        painter,
        center,
        scale,
        stroke,
    };

    match glyph {
        NavGlyph::Home => {
            pen.line(&[(3.0, 11.4), (12.0, 3.6), (21.0, 11.4)]);
            pen.line(&[(5.4, 9.7), (5.4, 20.2), (18.6, 20.2), (18.6, 9.7)]);
            pen.line(&[(9.8, 20.2), (9.8, 14.4), (14.2, 14.4), (14.2, 20.2)]);
        }
        NavGlyph::Versions => {
            pen.rounded(&FOLDER, 1.5);
        }
        NavGlyph::Resources => {
            pen.rounded(&FOLDER, 1.5);
            pen.line(&[(12.0, 11.4), (12.0, 16.0)]);
            pen.line(&[(9.6, 13.8), (12.0, 16.2), (14.4, 13.8)]);
        }
        NavGlyph::Settings => {
            // 顶角从 0° 起排，六条边才是「上边水平」的 —— 从 30° 起排会变成
            // 尖角朝上，看着像一枚徽章而不是齿轮。
            //
            // 圆角只给 1.9：2.8 在 20px 上会让六条直边几乎消失，缩成一个圆环，
            // 和中间的圆叠在一起就成了张唱片。留一点直角，才认得出是六边形。
            let mut hex = [(0.0f32, 0.0f32); 6];
            for (i, slot) in hex.iter_mut().enumerate() {
                let a = i as f32 * 60.0f32.to_radians();
                *slot = (12.0 + 9.4 * a.cos(), 12.0 + 9.4 * a.sin());
            }
            pen.rounded(&hex, 1.9);
            pen.circle(12.0, 12.0, 3.4);
        }
        NavGlyph::Personalize => {
            // 笔杆竖直朝上；刷毛是下宽上窄的扇面，毛口三道波浪。
            // 缩到 20px 时，一整块平底会糊成一只瓶子，波浪口才认得出是毛。
            pen.rounded(&[(11.3, 3.0), (12.7, 3.0), (12.7, 8.2), (11.3, 8.2)], 0.05);
            pen.rounded(&[(10.1, 8.2), (13.9, 8.2), (13.9, 11.4), (10.1, 11.4)], 0.05);
            pen.line_close(&[
                (10.1, 11.4),
                (7.6, 18.0),
                (9.0, 18.6),
                (10.5, 16.8),
                (12.0, 18.8),
                (13.5, 16.8),
                (15.0, 18.6),
                (16.4, 18.0),
                (13.9, 11.4),
            ]);
        }
        NavGlyph::Trash => {
            // 盖、提手、桶身、两道竖纹。桶身往上收一点（上宽下窄）：等宽的
            // 两条边缩到 20px 会读成一只方盒子。
            pen.line(&[(4.4, 6.6), (19.6, 6.6)]);
            pen.line(&[(9.6, 6.6), (9.6, 4.4), (14.4, 4.4), (14.4, 6.6)]);
            pen.line(&[(6.6, 6.6), (7.4, 19.6), (16.6, 19.6), (17.4, 6.6)]);
            pen.line(&[(10.5, 10.2), (10.5, 16.0)]);
            pen.line(&[(13.5, 10.2), (13.5, 16.0)]);
        }
        NavGlyph::More => {
            for (x0, y0) in [(3.2, 3.2), (13.1, 3.2), (3.2, 13.1), (13.1, 13.1)] {
                pen.rounded(
                    &[(x0, y0), (x0 + 7.7, y0), (x0 + 7.7, y0 + 7.7), (x0, y0 + 7.7)],
                    1.9,
                );
            }
        }
    }
}

/// 版本管理 / 资源下载共用的文件夹外形。
const FOLDER: [(f32, f32); 6] = [
    (3.0, 6.4),
    (9.5, 6.4),
    (11.4, 8.9),
    (21.0, 8.9),
    (21.0, 18.8),
    (3.0, 18.8),
];

/// 把一个多边形的每个角用二次曲线抹圆，返回新的顶点序列。
///
/// 圆角半径会被夹到相邻两条边的一半以内 —— 否则短边上的两个圆角会互相
/// 吃掉对方，多边形会自己拧成麻花。
fn rounded_outline(pts: &[(f32, f32)], radius: f32) -> Vec<(f32, f32)> {
    let n = pts.len();
    if n < 3 {
        return pts.to_vec();
    }
    /// 每个角上用几段折线近似那截圆弧。6 段在 20px 上已经看不出棱角。
    const STEPS: usize = 6;
    let mut out: Vec<(f32, f32)> = Vec::with_capacity(n * (STEPS + 1));
    for i in 0..n {
        let prev = pts[(i + n - 1) % n];
        let here = pts[i];
        let next = pts[(i + 1) % n];

        let v1 = (prev.0 - here.0, prev.1 - here.1);
        let v2 = (next.0 - here.0, next.1 - here.1);
        let l1 = (v1.0 * v1.0 + v1.1 * v1.1).sqrt();
        let l2 = (v2.0 * v2.0 + v2.1 * v2.1).sqrt();
        if l1 < 1e-4 || l2 < 1e-4 {
            out.push(here);
            continue;
        }
        let r = radius.min(l1 * 0.5).min(l2 * 0.5);
        let a = (here.0 + v1.0 / l1 * r, here.1 + v1.1 / l1 * r);
        let b = (here.0 + v2.0 / l2 * r, here.1 + v2.1 / l2 * r);
        out.push(a);
        for s in 1..STEPS {
            let t = s as f32 / STEPS as f32;
            let m = 1.0 - t;
            out.push((
                m * m * a.0 + 2.0 * m * t * here.0 + t * t * b.0,
                m * m * a.1 + 2.0 * m * t * here.1 + t * t * b.1,
            ));
        }
        out.push(b);
    }
    out
}
/// 把设计格坐标翻译成屏幕坐标的一支笔。
struct GlyphPen<'a> {
    painter: &'a Painter,
    center: Pos2,
    scale: f32,
    stroke: Stroke,
}

impl GlyphPen<'_> {
    fn at(&self, x: f32, y: f32) -> Pos2 {
        Pos2::new(
            self.center.x + (x - 12.0) * self.scale,
            self.center.y + (y - 12.0) * self.scale,
        )
    }

    /// 一条不闭合的折线。
    fn line(&self, pts: &[(f32, f32)]) {
        self.poly(pts, false);
    }

    /// 一条首尾相接的折线。
    fn line_close(&self, pts: &[(f32, f32)]) {
        self.poly(pts, true);
    }

    fn poly(&self, pts: &[(f32, f32)], closed: bool) {
        if pts.len() < 2 {
            return;
        }
        let mut path: Vec<Pos2> = pts.iter().map(|&(x, y)| self.at(x, y)).collect();
        if closed {
            path.push(path[0]);
        }
        // 顶点补圆帽：折线本身是方头的，拐角和收笔处不补齐会露出小缺口。
        let r = self.stroke.width * 0.5;
        for p in &path {
            self.painter.circle_filled(*p, r, self.stroke.color);
        }
        self.painter.add(Shape::line(path, self.stroke));
    }

    /// 倒角多边形：每个角用一段二次曲线抹圆，半径自动收到边长的一半以内。
    fn rounded(&self, pts: &[(f32, f32)], radius: f32) {
        self.poly(&rounded_outline(pts, radius), true);
    }

    fn circle(&self, cx: f32, cy: f32, r: f32) {
        self.painter
            .circle_stroke(self.at(cx, cy), r * self.scale, self.stroke);
    }
}
/// 二级目录的返回行：「‹ 版本管理」，点一下退回一级。
///
/// 不做成 [`nav_item`] 那样一整块高亮——它不是同级的页面入口，
/// 而是「你现在在这一层里」的说明，点击只是附带能力。
pub fn nav_back(ui: &mut Ui, text: &str) -> Response {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 30.0), Sense::click());

    let hot = hover_t(ui.ctx(), response.id.with("hover"), response.hovered());
    if hot > 0.0 {
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(RADIUS_CONTROL),
            hover_fill(Color32::TRANSPARENT, CARD_HOVER, hot),
        );
    }

    ui.painter().text(
        rect.left_center() + Vec2::new(12.0, 0.0),
        Align2::LEFT_CENTER,
        format!("‹ {text}"),
        FontId::new(12.5, egui::FontFamily::Proportional),
        TEXT_FAINT,
    );

    hand(response)
}

/// 二级目录里的页面项：比一级项左缩进一格，看得出它归属上面那一行。
///
/// 选中底同样由 [`NavHighlight`] 统一画：一级与二级目录换层时，那一块
/// 会跟着滑到新的位置，而不是各画各的、换层瞬间凭空跳一下。
pub fn nav_item_sub(ui: &mut Ui, text: &str, selected: bool) -> Response {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 32.0), Sense::click());

    let hot = hover_t(
        ui.ctx(),
        response.id.with("hover"),
        !selected && response.hovered(),
    );
    if hot > 0.0 {
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(RADIUS_CONTROL),
            hover_fill(Color32::TRANSPARENT, CARD_HOVER, hot),
        );
    }

    let color = if selected { accent_strong() } else { TEXT_WEAK };
    ui.painter().text(
        rect.left_center() + Vec2::new(26.0, 0.0),
        Align2::LEFT_CENTER,
        text,
        FontId::new(12.5, egui::FontFamily::Proportional),
        color,
    );

    hand(response)
}

/// 二级目录里的「动作项」：长得和 [`nav_item_sub`] 一样，但它不是一页 ——
/// 点下去会发生一件事（比如弹出资源管理器）。
///
/// 不能点的时候字变淡、连点击都不收：留一个按得下去却什么都不发生的行，
/// 比灰着更让人困惑。
pub fn nav_action_sub(ui: &mut Ui, text: &str, enabled: bool, centered: bool) -> Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 32.0), sense);

    let hot = hover_t(
        ui.ctx(),
        response.id.with("hover"),
        enabled && response.hovered(),
    );
    if hot > 0.0 {
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(RADIUS_CONTROL),
            hover_fill(Color32::TRANSPARENT, CARD_HOVER, hot),
        );
    }

    let color = if enabled { TEXT_WEAK } else { TEXT_FAINT };
    let (pos, align) = if centered {
        (rect.center(), Align2::CENTER_CENTER)
    } else {
        (rect.left_center() + Vec2::new(26.0, 0.0), Align2::LEFT_CENTER)
    };
    ui.painter().text(
        pos,
        align,
        text,
        FontId::new(12.5, egui::FontFamily::Proportional),
        color,
    );

    if enabled { hand(response) } else { response }
}

/// 状态点 + 文字，用在标题栏的账号状态。
pub fn status_dot(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(8.0, 8.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 3.5, color);
}

/// 标题栏右侧的账户块：头像 + 名字，整块都能点。
///
/// 头像和名字放进同一个描边圆角里，而不是「一颗悬在外面的头像 + 一个按钮」。
/// 分开摆的时候，头像浮在框外、名字缩在框里，看着像两个不相关的东西；
/// 收进一个框之后，它们才是「同一个账户的两种表示」。
///
/// `skin` 为 None 或名字为空都会退化：没有纹理就画首字母，没有账号就
/// 只画一个灰点 —— 调用方不用为这两种情况分支。
pub fn account_chip(
    ui: &mut Ui,
    name: &str,
    muted: bool,
    skin: Option<&egui::TextureHandle>,
) -> Response {
    let font = FontId::new(12.0, egui::FontFamily::Proportional);
    // 名字压在顶栏上：颜色跟着顶栏走（实心主题色时按对比度挑，
    // 白底透壁纸时退回正文色），未配置那种「淡一点」靠半透明实现。
    let base_ink = titlebar_ink();
    let ink = if muted {
        let [r, g, b, _] = base_ink.to_array();
        Color32::from_rgba_unmultiplied(r, g, b, 170)
    } else {
        base_ink
    };
    let galley = ui.painter().layout_no_wrap(name.to_owned(), font, ink);
    // 高度 28：比窗口按钮（26）略高一点，视觉上它才是这一段的「主」。
    let height = 28.0;
    let width = galley.size().x + height + 10.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());

    // 圆角 6，不做成完整胶囊（那要 14）。
    //
    // 头像那圈圆角是 `AVATAR_ROUNDING`（0.14 × 22 ≈ 3px，几乎是方角），
    // 外壳却圆成半圆，两者放在一起就是一个圆肚里嵌着一块方砖，很不协调。
    // 6px 让外框也跟着"只是磨了个角"，跟头像属于同一族弧度。
    const CHIP_ROUNDING: u8 = RADIUS_CHIP;
    // 胶囊是「浮在主题色上的一层膜」：亮主题色上蒙一层白，深主题色上蒙一层黑。
    // 一律用白的话，白色/黄色主题下等于什么都没有，胶囊会消失。
    let veil = |a: u8| {
        let [r, g, b, _] = titlebar_ink().to_array();
        Color32::from_rgba_unmultiplied(r, g, b, a)
    };
    // 悬停只是把这层膜加浓一点：膜本身是半透明的，走 alpha 插值才不会在
    // 中间那几帧先冒出一块更白/更黑的实色。
    let chip_hot = hover_t(ui.ctx(), response.id.with("hover"), response.hovered());
    let fill = veil((24.0 + 22.0 * chip_hot).round() as u8);
    ui.painter()
        .rect_filled(rect, CornerRadius::same(CHIP_ROUNDING), fill);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(CHIP_ROUNDING),
        Stroke::new(1.0, veil(60)),
        StrokeKind::Inside,
    );

    // 头像贴着左边内缘，直径比胶囊矮 6px，上下各留 3px。
    let side = height - 6.0;
    let avatar = egui::Rect::from_min_size(
        egui::pos2(rect.left() + 3.0, rect.top() + 3.0),
        Vec2::splat(side),
    );
    draw_avatar(ui, avatar, name, skin);

    let text_pos = egui::pos2(
        avatar.right() + 6.0,
        rect.center().y - galley.size().y / 2.0,
    );
    ui.painter().galley(text_pos, galley, ink);

    hand(response)
}

/// 标题栏右侧的窗口控制按钮。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WindowIcon {
    Minimize,
    Close,
}

/// 画一个窗口控制按钮：平时只是灰图标，悬停才浮出底色；
/// 关闭键悬停变红，和系统标题栏的约定一致。
pub fn window_button(ui: &mut Ui, icon: WindowIcon, is_close: bool) -> Response {
    let size = Vec2::new(36.0, 26.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());

    // 这些键的配色得跟着顶栏走：实心主题色时按对比度挑墨色，白底透壁纸
    // 时退回正文色；悬停铺一层同色的半透明（关闭键仍走红，跟系统一致）。
    let hot = hover_t(ui.ctx(), response.id.with("hover"), response.hovered());
    if hot > 0.0 {
        // 悬停底色跟着墨色走：深色主题色上不能铺白（看不见）。
        let [r, g, b, _] = titlebar_ink().to_array();
        // 关闭键的红色从第一帧就是满的，只推透明度上来 —— 半透明的红压在
        // 墨色膜上会发浑，而它得比旁边几个键更早亮起来才像「要关掉了」。
        let fill = if is_close {
            Color32::from_rgba_unmultiplied(
                DANGER.r(),
                DANGER.g(),
                DANGER.b(),
                (hot * 255.0).round() as u8,
            )
        } else {
            Color32::from_rgba_unmultiplied(r, g, b, (34.0 * hot).round() as u8)
        };
        ui.painter()
            .rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), fill);
    }

    let color = if is_close && hot > 0.0 {
        hover_fill(titlebar_ink(), Color32::WHITE, hot)
    } else {
        titlebar_ink()
    };
    let c = rect.center();
    let stroke = Stroke::new(1.3, color);
    let half = 4.5;
    let painter = ui.painter();
    match icon {
        WindowIcon::Minimize => {
            painter.line_segment(
                [
                    Pos2::new(c.x - half, c.y + 2.5),
                    Pos2::new(c.x + half, c.y + 2.5),
                ],
                stroke,
            );
        }
        WindowIcon::Close => {
            painter.line_segment(
                [
                    Pos2::new(c.x - half, c.y - half),
                    Pos2::new(c.x + half, c.y + half),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(c.x + half, c.y - half),
                    Pos2::new(c.x - half, c.y + half),
                ],
                stroke,
            );
        }
    }

    hand(response)
}
#[cfg(test)]
mod tests {
    use super::*;

    /// 没有背景图的时候，各块底色必须还是原来的不透明原色。
    ///
    /// 滑杆上的值留着不冲突：玩家清掉背景再换一张，之前调的手感还在；
    /// 但没有图可透的时候界面得和「没有这套功能」时一模一样。
    #[test]
    fn without_a_wallpaper_every_panel_stays_opaque() {
        set_wallpaper(false);
        set_alphas(aicraft_core::settings::UiAlphas {
            chrome: 130,
            background: 110,
            card: 140,
        });
        // 顶栏是主题色、且不依赖壁纸开关：它永远实心。
        assert_eq!(panel_titlebar(), accent_fill());
        assert_eq!(panel_titlebar().a(), 255);
        assert_eq!(panel(), PANEL);
        assert_eq!(bg_bottom(), BG_BOTTOM);
        assert_eq!(card_fill(), CARD);

        with_a_wallpaper_each_panel_keeps_its_own_alpha();
    }

    /// 下拉框右端那枚箭头，要靠尖端位置表达「朝下 / 朝上」。
    ///
    /// 收起时尖端必须在中心之下（箭头朝下），展开时在上（朝上）；
    /// 中途那一下必须穿过中心附近 —— 穿不过去就是「跳到另一边」而不是翻面。
    #[test]
    fn the_combo_chevron_flips_through_its_own_centre() {
        let c = Pos2::new(100.0, 50.0);
        let (closed_tip, _, _) = chevron_points(c, 0.0);
        let (open_tip, _, _) = chevron_points(c, 1.0);
        assert!(closed_tip.y > c.y, "收起时尖端该在中心之下");
        assert!(open_tip.y < c.y, "展开时尖端该在中心之上");

        let (mid_tip, _, _) = chevron_points(c, 0.5);
        assert!(
            (mid_tip.y - c.y).abs() < 0.01,
            "走到一半时尖端应当正好穿过中心，实际 {}",
            mid_tip.y
        );

        // 越界要钳住：进度是动画算出来的，偶尔会溢出一点点。
        let (over_tip, _, _) = chevron_points(c, 2.0);
        let (under_tip, _, _) = chevron_points(c, -1.0);
        assert!((over_tip.y - open_tip.y).abs() < 1e-6);
        assert!((under_tip.y - closed_tip.y).abs() < 1e-6);
    }

    /// 入场位移是单调收敛的：起点满偏移，终点必须精确落在 0。
    ///
    /// 落位那一帧差几个像素，卡片和按钮就会永远差一点点没对齐；
    /// 这条用例盯的就是那个尾巴。
    #[test]
    fn the_intro_slide_ends_exactly_in_place() {
        let from = Vec2::new(-146.0, 0.0);
        let start = intro_offset(0.0, from);
        assert!((start - from).length() < 0.01, "起点该是完全偏移，实际 {start:?}");
        let end = intro_offset(1.0, from);
        assert!(end.length() < 1e-6, "终点必须归零，实际 {end:?}");
        // 中途单调变小：不许先冲过头再回来（那会看着弹一下）。
        let mut prev = start.length();
        for step in 1..=10 {
            let now = intro_offset(step as f32 / 10.0, from).length();
            assert!(now <= prev + 1e-6, "第 {step} 步位移变大了：{prev} -> {now}");
            prev = now;
        }
    }

    /// 弹窗从缩一圈长到原尺寸，中间略过冲，落位必须是 1.0。
    ///
    /// 停在放大状态会一直糊着，停在缩小状态会永远差一圈 —— 两头都得钉死。
    #[test]
    fn a_dialog_pops_out_and_lands_on_its_real_size() {
        assert!((dialog_pop_scale(0.0) - DIALOG_POP_FROM).abs() < 1e-4);
        assert!((dialog_pop_scale(1.0) - 1.0).abs() < 1e-4);
        // 中间要过冲一点点 —— 那一下过冲才是「弹」的感觉。
        let peak = (0..=100)
            .map(|i| dialog_pop_scale(i as f32 / 100.0))
            .fold(f32::MIN, f32::max);
        assert!(peak > 1.0, "弹出过程中应当略微过冲，实测峰值 {peak}");
        // 过冲是「一点点」，不是整张卡片放大一圈。
        assert!(peak < 1.05, "过冲太大，实测峰值 {peak}");
    }

    /// 关掉动画时一帧都不播：直接说「不用管」，并且记下这一轮不播。
    #[test]
    fn a_dialog_stands_still_when_animations_are_off() {
        let ctx = egui::Context::default();
        let mut slot = Some(Some(Clock::new()));
        assert!(dialog_pop(&mut slot, false, &ctx).is_none());
        assert_eq!(
            slot,
            Some(None),
            "关掉动画时也要记成「演完了」，别下帧又从头算"
        );
    }

    /// 已经播完的弹窗再问一次，仍然是「不用管」—— 不许重新播放。
    ///
    /// 这是「反复弹」那个 bug 的钉子：卡片会一直开着，播完清空计时再来一帧
    /// 就等于每 0.20 秒重弹一次。
    #[test]
    fn a_finished_pop_hands_the_scale_back_to_one() {
        let ctx = egui::Context::default();
        let mut slot = Some(Some(Clock::at(5.0)));
        assert!(dialog_pop(&mut slot, true, &ctx).is_none());
        assert_eq!(slot, Some(None), "播完就该记成「演完了」");
        for _ in 0..30 {
            assert!(
                dialog_pop(&mut slot, true, &ctx).is_none(),
                "播完的弹窗不该再弹一遍"
            );
        }
        assert_eq!(slot, Some(None));
    }

    /// 掉帧时一帧最多往前推 1/30 秒：一格跨完就等于没有动画。
    ///
    /// 这条钉的是「切后台再回来、动画直接演完」那个老毛病：早先按墙钟算，
    /// 中间隔了多久就一口气跳多远。
    #[test]
    fn a_dropped_frame_never_jumps_the_clock_forward() {
        let ctx = egui::Context::default();
        let mut clock = Clock::new();
        // 第一帧只是起跑：这一刻的 dt 记的是「建钟之前」过去的时间。
        assert_eq!(clock.dt(&ctx), 0.0, "第一帧不该推进");
        let mut sum = 0.0;
        for i in 0..10 {
            let step = clock.dt(&ctx);
            assert!(
                step <= 1.0 / 30.0 + 1e-6,
                "第 {i} 帧走了 {step} 秒，超过 1/30"
            );
            sum += step;
        }
        assert!(
            (clock.elapsed() - sum).abs() < 1e-6,
            "钟上的累计应当正好是每帧之和：{} vs {sum}",
            clock.elapsed()
        );
    }

    /// 光读不推：同一帧里几处各读一次，读到的必须是同一个数。
    #[test]
    fn reading_the_clock_does_not_advance_it() {
        let clock = Clock::at(0.4);
        assert_eq!(clock.elapsed(), 0.4);
        assert_eq!(clock.elapsed(), 0.4);
    }

    /// 第一次问的时候要从缩一圈开始，而不是一上来就满尺寸。
    #[test]
    fn a_fresh_pop_starts_from_the_small_size() {
        let ctx = egui::Context::default();
        let mut slot: Option<Option<Clock>> = None;
        let first = dialog_pop(&mut slot, true, &ctx).expect("第一次问要开始计时");
        assert!(
            (first - DIALOG_POP_FROM).abs() < 0.02,
            "第一帧该接近起始尺寸 {DIALOG_POP_FROM}，实测 {first}"
        );
        assert!(matches!(slot, Some(Some(_))), "计时该记下了");
    }

    /// 关掉动画时一帧都不播：`intro_progress` 要立刻返回 None。
    #[test]
    fn the_intro_stays_silent_when_animations_are_off() {
        let ctx = egui::Context::default();
        let mut slot = Some(Clock::new());
        assert!(intro_progress(&mut slot, false, &ctx).is_none());
        assert!(slot.is_none(), "关掉动画时要把时间戳抹掉，别留着下帧再算");
    }

    /// 侧栏宽度在两种宽度之间过渡：起点是主界面宽度，终点是管理页宽度。
    #[test]
    fn the_sidebar_width_grows_from_the_main_width_to_the_manage_width() {
        const MAIN: f32 = 146.0;
        const MANAGE: f32 = 178.0;
        assert_eq!(nav_width_at(0.0, MAIN, MANAGE), MAIN, "起步该正好是主界面的宽度");
        assert_eq!(nav_width_at(1.0, MAIN, MANAGE), MANAGE, "终点该正好是管理页的宽度");
        // 中途一直在变宽、不回头。
        let mut prev = MAIN;
        for step in 1..=20 {
            let now = nav_width_at(step as f32 / 20.0, MAIN, MANAGE);
            assert!(now > prev, "第 {step} 步没有继续变宽：{prev} -> {now}");
            prev = now;
        }
        // 三次缓出：先快后慢，走到一半时应已过了中点。
        let half = nav_width_at(0.5, MAIN, MANAGE);
        assert!(half > (MAIN + MANAGE) / 2.0, "应当先快后慢，实测半程 {half}");
        // 超出范围的进度夹回去，不会算出比起点更窄、比终点更宽。
        assert_eq!(nav_width_at(-0.5, MAIN, MANAGE), MAIN);
        assert_eq!(nav_width_at(1.5, MAIN, MANAGE), MANAGE);
        // 起点终点对调即可反向（收回时用）。
        assert_eq!(nav_width_at(0.0, MANAGE, MAIN), MANAGE);
        assert_eq!(nav_width_at(1.0, MANAGE, MAIN), MAIN);
    }

    /// 文字跟着栏宽一起淡入：起步完全透明，中途半可见，到终点才完全可见。
    #[test]
    fn the_sidebar_text_fades_in_as_the_width_grows() {
        assert_eq!(nav_content_alpha(0.0), 0.0, "起步帧文字该完全看不见");
        assert_eq!(nav_content_alpha(1.0), 1.0, "落位时文字该完全可见");
        let mut prev = 0.0f32;
        for step in 1..=20 {
            let now = nav_content_alpha(step as f32 / 20.0);
            assert!(now > prev, "第 {step} 步没有更清楚一点：{prev} -> {now}");
            prev = now;
        }
        let half = nav_content_alpha(0.5);
        assert!(half > 0.0 && half < 1.0, "中途该是半可见，实测 {half}");
        assert_eq!(nav_content_alpha(-0.5), 0.0);
        assert_eq!(nav_content_alpha(1.5), 1.0);
    }

    /// 新起跑的第一帧：宽 146、字全透明；半途两样都在走；演到时长走到头清槽
    /// 并精确落在终态（178、完全可见）；关掉动画一步到终态、一步都不插值。
    #[test]
    fn a_restarted_width_transition_starts_from_the_old_width() {
        const NARROW: NavShape = NavShape::new(146.0, 0.0);
        const WIDE: NavShape = NavShape::new(178.0, 1.0);
        let ctx = egui::Context::default();
        let mut tween = NavTween::starting(NARROW, WIDE);
        let first = tween.shape(true, &ctx);
        assert_eq!(first, NARROW, "第一帧该停在 146、文字完全透明，不能闪一下");
        assert!(tween.running(), "刚起跑时时钟要留着，下一帧继续推进");
        // 半途：宽已经长出去一些，字也露出来一些，但两头都还没到。
        let mut midway = NavTween::at(NARROW, WIDE, NAV_WIDTH_SECS / 2.0);
        let mid = midway.shape(true, &ctx);
        assert!(
            mid.width > 146.0 && mid.width < 178.0,
            "半程宽度该在两者之间：{}",
            mid.width
        );
        assert!(
            mid.content_alpha > 0.0 && mid.content_alpha < 1.0,
            "半程文字该是半可见：{}",
            mid.content_alpha
        );
        assert!(midway.running(), "半程还在播，时钟不能提前清");
        // `current` 只读不推进：和刚刚那一帧算出的一样；站定的就是终态。
        assert_eq!(midway.current(), mid);
        assert_eq!(NavTween::settled(WIDE).current(), WIDE);
        // 关掉动画：直接到终点，并把时钟清掉。
        let mut instant = NavTween::starting(NARROW, WIDE);
        let off = instant.shape(false, &ctx);
        assert_eq!(off, WIDE, "关掉动画必须直接到终点宽度与完全不透明");
        assert!(!instant.running(), "关掉动画要把时钟抹掉");
        // 槽本来就是 None（早就演完了）：也给终态。
        let mut done = NavTween::settled(WIDE);
        assert_eq!(done.shape(true, &ctx), WIDE);
        // 时钟走到头：清槽 + 终态，不会停在半宽或半透明。
        let mut ending = NavTween::at(NARROW, WIDE, NAV_WIDTH_SECS + 0.05);
        assert_eq!(ending.shape(true, &ctx), WIDE);
        assert!(!ending.running(), "演完要把时钟清掉");
    }

    /// 同一条过渡反过来用：178 → 146、文字从完全可见淡出到完全透明
    /// （账户页左栏退场）。`start` 可以在中途换方向重起。
    #[test]
    fn the_same_tween_narrows_the_sidebar_and_fades_its_text_out() {
        let ctx = egui::Context::default();
        let wide = NavShape::new(178.0, 1.0);
        let narrow = NavShape::new(146.0, 0.0);
        let mut tween = NavTween::starting(wide, narrow);
        assert_eq!(tween.shape(true, &ctx), wide, "退场第一帧该还是 178、完全可见");
        let mut midway = NavTween::at(wide, narrow, NAV_WIDTH_SECS / 2.0);
        let mid = midway.shape(true, &ctx);
        assert!(mid.width > 146.0 && mid.width < 178.0, "半程该在两种宽度之间");
        assert!(
            mid.content_alpha > 0.0 && mid.content_alpha < 1.0,
            "半程文字该正在淡出"
        );
        let mut ending = NavTween::at(wide, narrow, NAV_WIDTH_SECS + 0.05);
        assert_eq!(ending.shape(true, &ctx), narrow, "演完该正好收到 146、完全透明");
        assert!(!ending.running());

        // 中途改主意：从当前形态接着走，而不是从旧的起点重来。
        let held = midway.current();
        midway.start(held, wide);
        let first = midway.shape(true, &ctx);
        assert_eq!(first.width, held.width, "重起后第一帧该接着当前宽度走");
        assert_eq!(first.content_alpha, held.content_alpha);
    }

    /// 宽度不变、只换文字（主界面导航在账户页收完后从 146 以透明度淡入）：
    /// 全程宽度不晃，文字从 0 到 1。
    #[test]
    fn a_tween_can_keep_the_width_and_only_fade_the_text_in() {
        let ctx = egui::Context::default();
        let hidden = NavShape::new(146.0, 0.0);
        let shown = NavShape::new(146.0, 1.0);
        let mut tween = NavTween::starting(hidden, shown);
        assert_eq!(tween.shape(true, &ctx), hidden);
        let mut midway = NavTween::at(hidden, shown, NAV_WIDTH_SECS / 2.0);
        let mid = midway.shape(true, &ctx);
        assert_eq!(mid.width, 146.0, "宽度不该跟着动");
        assert!(mid.content_alpha > 0.0 && mid.content_alpha < 1.0);
        let mut ending = NavTween::at(hidden, shown, NAV_WIDTH_SECS + 0.05);
        assert_eq!(ending.shape(true, &ctx), shown);
        assert!(!ending.running());
    }

    /// 顶栏是实心主题色，压在它上面的字必须每套主题都读得清。
    ///
    /// 这条用例把十六种主题挨个走一遍，算 [`ink_on_accent`] 与 [`accent_fill`]
    /// 的对比度。4.5:1 是 WCAG AA 对小字的门槛；挑色逻辑要是退化成「一律白色」，
    /// 黄色那套会掉到 1.4:1，这条用例会当场失败。
    #[test]
    fn every_theme_keeps_the_title_bar_text_readable() {
        // 这条也要改 ACTIVE_THEME，跟选中卡片那条串起来跑。
        let _guard = SWITCH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for color in aicraft_core::settings::ThemeColor::ALL {
            ACTIVE_THEME.store(accent_index(color), Ordering::Relaxed);
            let ink = ink_on_accent();
            let fill = accent_fill();
            let ratio = contrast_ratio(ink, fill);
            assert!(
                ratio >= 4.5,
                "{:?} 上顶栏文字对比度只有 {:.2}:1",
                color,
                ratio
            );
        }
        // 收尾：还原成默认色，别影响同进程里别的用例。
        ACTIVE_THEME.store(0, Ordering::Relaxed);
    }

    /// 选中卡片的光晕要跟着主题色走。
    ///
    /// 描边用的是 `accent_fill()`，光晕要是写死一个绿色，换主题色之后
    /// 描边和光晕各说各话——选中的那张卡会浮着一层对不上的旧颜色。
    #[test]
    fn the_selected_card_glows_in_the_theme_colour() {
        let _guard = SWITCH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for color in aicraft_core::settings::ThemeColor::ALL {
            ACTIVE_THEME.store(accent_index(color), Ordering::Relaxed);
            let glow = selected_card().shadow.color;
            assert_eq!(
                glow,
                with_alpha(accent_fill(), 46),
                "{:?} 那套主题下，选中卡的光晕没跟着描边走",
                color
            );
            // 更要紧的是：光晕不能还是原来那个写死的薄荷绿。
            // 换到别的主题色之后，它必须真的跟着变——这条是给回归兜底的。
            if color != aicraft_core::settings::ThemeColor::Lime {
                assert_ne!(
                    glow,
                    Color32::from_rgba_unmultiplied(0x10, 0xB9, 0x81, 46),
                    "{:?} 那套主题下，光晕还停在旧的薄荷绿上",
                    color
                );
            }
        }
        // 收尾：还原成默认色，别影响同进程里别的用例。
        ACTIVE_THEME.store(0, Ordering::Relaxed);
    }

    /// 跟上面那个用例共用同一组全局原子量，所以并到同一个测试里跑：
    /// cargo test 默认多线程，两个用例同时改全局状态会互相踩。
    fn with_a_wallpaper_each_panel_keeps_its_own_alpha() {
        set_wallpaper(true);
        set_alphas(aicraft_core::settings::UiAlphas {
            chrome: 200,
            background: 160,
            card: 240,
        });
        // 顶栏不跟滑杆走了：它压成实心主题色，有没有壁纸都一样。
        assert_eq!(panel_titlebar(), accent_fill());
        assert_eq!(panel_titlebar().a(), 255);
        // 侧栏仍旧跟着那根滑杆。
        assert_eq!(panel().a(), 200);
        assert_eq!(bg_bottom().a(), 160);
        assert_eq!(card_fill().a(), 240);
        // Color32 是预乘的，所以只看 alpha：调子还是那一支白/浅灰蓝。

        // 收尾：把全局状态还原，免得影响同进程里别的用例。
        set_wallpaper(false);
        set_alphas(aicraft_core::settings::UiAlphas::default());
        with_a_transparent_titlebar_the_wallpaper_shows_through();
        the_translucent_title_bar_stays_readable_on_any_wallpaper();
    }

    /// 勾了「透明标题栏」之后：顶栏跟着那根滑杆透，但不会透到墨色压不住字。
    ///
    /// 跟上面两个用例共用同一组全局原子量，所以并进同一条链路跑 ——
    /// `cargo test` 默认多线程，几个用例同时改全局状态会互相踩。
    fn with_a_transparent_titlebar_the_wallpaper_shows_through() {
        set_wallpaper(true);
        set_alphas(aicraft_core::settings::UiAlphas {
            chrome: 200,
            background: 160,
            card: 240,
        });
        set_transparent_titlebar(true);
        // 滑杆 200 比封底实，就按滑杆来：换成跟侧栏一样的半透明白，
        // 壁纸从底下透上来。比的是「同一支色换成这个 alpha」——Color32
        // 是预乘的，直接比 RGB 会看到被 alpha 缩过的值，那不是换了颜色。
        assert_eq!(panel_titlebar(), with_alpha(PANEL, 200));
        // 白底透壁纸之后，字不能再是「主题色上最清楚的那个」：
        // 薄荷绿主题会挑白字，压在亮壁纸透上来的白雾上就没了。
        assert_eq!(titlebar_ink(), TEXT);

        // 把滑杆拉到最透，顶栏也得留住封底 —— 否则窗口按钮没地方落脚。
        set_alphas(aicraft_core::settings::UiAlphas {
            chrome: 0,
            background: 160,
            card: 240,
        });
        assert_eq!(panel_titlebar().a(), TITLEBAR_MIN_ALPHA);

        // 没背景图时，勾了也白勾：底下没图可透，得退回实心，
        // 墨色也跟着回到「压在主题色上」那一套。
        set_wallpaper(false);
        assert_eq!(panel_titlebar(), accent_fill());
        assert_eq!(titlebar_ink(), ink_on_accent());

        // 收尾：把全局状态还原，免得影响同进程里别的用例。
        set_transparent_titlebar(false);
        set_alphas(aicraft_core::settings::UiAlphas::default());
        set_wallpaper(false);
    }

    /// 半透明顶栏最坏的情况：底下压着一张纯黑壁纸。
    ///
    /// 这时合成出来的底色就是那层白自己被 alpha 缩过的样子，是顶栏
    /// 能遇到的最暗的底。正文色压在这上面还得过 4.5:1，否则深色壁纸
    /// 下标题就糊了 —— [`TITLEBAR_MIN_ALPHA`] 就是按这条反推的。
    fn the_translucent_title_bar_stays_readable_on_any_wallpaper() {
        let bar = with_alpha(PANEL, TITLEBAR_MIN_ALPHA);
        // Color32 是预乘的：bar 的 RGB 已经是「白 × alpha」之后的值，
        // 直接拿它当压在纯黑上的合成结果即可。
        let over_black = Color32::from_rgb(bar.r(), bar.g(), bar.b());
        let ratio = contrast_ratio(TEXT, over_black);
        assert!(
            ratio >= 4.5,
            "半透明顶栏压在纯黑壁纸上时，正文色只有 {ratio:.2}:1，读不清"
        );
    }

    /// 无头跑一帧：把输入框摆上去，可选地送一次右键按下/抬起。
    ///
    /// 返回输入框的中心点，后面模拟右键就点这儿。
    fn run_frame(
        ctx: &egui::Context,
        text: &mut String,
        id: Id,
        click: Option<(Pos2, bool)>,
    ) -> Pos2 {
        let mut events = Vec::new();
        if let Some((pos, pressed)) = click {
            events.push(egui::Event::PointerMoved(pos));
            events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Secondary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
        }

        let mut center = Pos2::ZERO;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 200.0))),
                events,
                ..Default::default()
            },
            |ui| {
                let mut resp = ui.add(egui::TextEdit::singleline(text).id(id));
                input_menu(&mut resp, text, false);
                center = resp.rect.center();
            },
        );
        // 不落地贴图，否则 egui 会在 drop 时抱怨有未应用的 delta。
        out.textures_delta.clear();
        center
    }

    /// 右键菜单最要紧的一条：右键不该把已经选好的一段字弄丢。
    ///
    /// egui 的 `pointer_interaction` 只看 `pointer.any_pressed()`，左右键都算，
    /// 右键一按就把选区塌成光标，菜单里的「复制」于是变成复制空气。
    /// `input_menu` 靠「没按键的帧记一份、右键抬起时塞回去」把这个坑填上。
    #[test]
    fn right_clicking_keeps_the_selection() {
        let ctx = egui::Context::default();
        let mut text = String::from("hello world");
        let id = Id::unique("input-menu-test");

        let center = run_frame(&ctx, &mut text, id, None);
        ctx.memory_mut(|m| m.request_focus(id));
        let mut state = TextEditState::load(&ctx, id).unwrap();
        state
            .cursor
            .set_char_range(Some(CCursorRange::select_all_str(&text)));
        state.store(&ctx, id);

        run_frame(&ctx, &mut text, id, None);
        run_frame(&ctx, &mut text, id, Some((center, true)));
        run_frame(&ctx, &mut text, id, Some((center, false)));

        let range = TextEditState::load(&ctx, id)
            .and_then(|state| state.cursor.char_range())
            .expect("右键之后选区该还在");
        assert_eq!(range.slice_str(&text), "hello world");
    }

    /// 点菜单按钮会让输入框失焦，失焦后 `TextEdit` 把选区压成光标，
    /// 于是「复制」拿到的是空的。`input_menu_selection` 要能从暂存里把那段字捞回来。
    #[test]
    fn the_selection_survives_losing_focus() {
        let ctx = egui::Context::default();
        let mut text = String::from("hello world");
        let id = Id::unique("input-menu-focus-test");
        let sel_key = id.with("input-menu-selection");

        run_frame(&ctx, &mut text, id, None);
        ctx.memory_mut(|m| m.request_focus(id));
        let mut state = TextEditState::load(&ctx, id).unwrap();
        state
            .cursor
            .set_char_range(Some(CCursorRange::select_all_str(&text)));
        state.store(&ctx, id);
        run_frame(&ctx, &mut text, id, None);

        ctx.memory_mut(|m| m.surrender_focus(id));
        run_frame(&ctx, &mut text, id, None);

        let range = input_menu_selection(&ctx, id, sel_key).expect("失焦后仍该记得刚才选了什么");
        assert_eq!(range.slice_str(&text), "hello world");
    }

    /// 剪切要同时做两件事：选中的字进剪贴板、文本里删掉它。
    #[test]
    fn cutting_puts_the_text_on_the_clipboard() {
        let ctx = egui::Context::default();
        let mut text = String::from("hello world");
        let id = Id::unique("input-menu-cut-test");

        input_menu_cut(
            &ctx,
            id,
            &mut text,
            CCursorRange::two(CCursor::new(6), CCursor::new(11)),
        );

        assert_eq!(text, "hello ");
        let copied: Vec<String> = ctx.output(|o| {
            o.commands
                .iter()
                .filter_map(|cmd| match cmd {
                    egui::OutputCommand::CopyText(s) => Some(s.clone()),
                    _ => None,
                })
                .collect()
        });
        assert_eq!(copied, ["world".to_owned()]);
    }

    /// 剪切要按字节删，中文一个字三个字节，用字符下标直接切会切在半个字上。
    #[test]
    fn cutting_counts_bytes_not_chars() {
        let text = String::from("中文abc");
        let bytes = input_menu_bytes(&text, &(CharIndex(1)..CharIndex(3)));
        assert_eq!(&text[bytes], "文a");
    }

    /// 正方形的四个角抹圆后，每角补出 7 个点（两端 + 5 段中间）。
    #[test]
    fn rounding_a_square_adds_vertices() {
        let square = [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)];
        let out = rounded_outline(&square, 2.0);
        assert_eq!(out.len(), 4 * 7);
    }

    /// 抹圆后的点必须仍落在原多边形里 —— 圆角只许往里收，不许往外鼓。
    #[test]
    fn rounding_never_leaves_the_square() {
        let square = [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)];
        for (x, y) in rounded_outline(&square, 3.0) {
            assert!((-0.001..=10.001).contains(&x), "x 越界：{x}");
            assert!((-0.001..=10.001).contains(&y), "y 越界：{y}");
        }
    }

    /// 半径比边长还大时夹到半条边，不能把矩形拧成别的形状。
    #[test]
    fn an_overlarge_radius_is_clamped_to_the_edge() {
        let rect = [(0.0, 0.0), (4.0, 0.0), (4.0, 20.0), (0.0, 20.0)];
        for (x, y) in rounded_outline(&rect, 100.0) {
            assert!((0.0..=4.0).contains(&x), "x 越界：{x}");
            assert!((0.0..=20.0).contains(&y), "y 越界：{y}");
        }
    }

    /// 顶点不足三个时没有「内角」可言，原样返回。
    #[test]
    fn fewer_than_three_points_are_left_alone() {
        let line = [(0.0, 0.0), (5.0, 5.0)];
        assert_eq!(rounded_outline(&line, 1.0), line.to_vec());
    }

    /// 十六种主题色一种都不能少，下标也得对得上。
    #[test]
    fn every_theme_color_lands_on_its_own_row() {
        use aicraft_core::settings::ThemeColor;
        assert_eq!(ThemeColor::ALL.len(), PALETTE.len());
        for (i, color) in ThemeColor::ALL.iter().enumerate() {
            assert_eq!(accent_index(*color), i, "{} 的下标不对", color.label());
        }
    }

    /// 默认的黄绿必须还是原来那套薄荷绿：换主题色不能顺手把默认观感改了。
    #[test]
    fn the_default_theme_is_the_mint_green_it_always_was() {
        let a = accent_of(aicraft_core::settings::ThemeColor::Lime);
        assert_eq!(a.base, Color32::from_rgb(0x10, 0xB9, 0x81));
        assert_eq!(a.soft, Color32::from_rgb(0xE6, 0xF7, 0xF0));
        assert_eq!(a.strong, Color32::from_rgb(0x04, 0x7E, 0x5A));
        assert_eq!(a.ink, Color32::WHITE);
    }

    /// 浅色主题色（白、黄、粉）压不住白字，字色必须换成深色，否则按钮上的
    /// 「启动游戏」会白得看不见。
    #[test]
    fn a_pale_theme_writes_dark_text_on_itself() {
        use aicraft_core::settings::ThemeColor;
        for color in [ThemeColor::White, ThemeColor::Yellow, ThemeColor::Pink] {
            let a = accent_of(color);
            assert_ne!(a.ink, Color32::WHITE, "{} 上的白字看不清", color.label());
        }
    }

    /// 深色主题色反过来：字得是白的。
    #[test]
    fn a_dark_theme_writes_white_text_on_itself() {
        use aicraft_core::settings::ThemeColor;
        for color in [
            ThemeColor::Gray,
            ThemeColor::Blue,
            ThemeColor::Purple,
            ThemeColor::Black,
        ] {
            assert_eq!(
                accent_of(color).ink,
                Color32::WHITE,
                "{} 上的字该是白的",
                color.label()
            );
        }
    }

    /// 换层不再左右推：旧的一层在前半程淡出、新的一层在后半程淡入，
    /// 两层从不同时可见（不会两行字叠在一处），首尾各自是完全可见的一层。
    #[test]
    fn the_old_layer_fades_out_before_the_new_one_fades_in() {
        assert_eq!(nav_layer_alpha(false, 0.0), 1.0, "起步时一级该完全可见");
        assert_eq!(nav_layer_alpha(true, 0.0), 0.0, "起步时二级不该露出来");
        assert_eq!(nav_layer_alpha(false, 1.0), 0.0, "到位后一级该完全退场");
        assert_eq!(nav_layer_alpha(true, 1.0), 1.0, "到位后二级该完全可见");
        assert_eq!(nav_swap_out(0.5), 0.0, "半程旧层刚好淡完");
        assert_eq!(nav_swap_in(0.5), 0.0, "半程新层还没开始");

        let mut steps = 1..=100;
        let mut previous_out = nav_swap_out(0.0);
        let mut previous_in = nav_swap_in(0.0);
        for step in steps.by_ref() {
            let p = step as f32 / 100.0;
            let out = nav_swap_out(p);
            let into = nav_swap_in(p);
            assert!(out <= previous_out, "旧层第 {step} 步反而变清楚了");
            assert!(into >= previous_in, "新层第 {step} 步反而变淡了");
            assert!(
                !(out > 0.0 && into > 0.0),
                "第 {step} 步两层同时可见：旧 {out}、新 {into}"
            );
            previous_out = out;
            previous_in = into;
        }
        // 旧层在 0.25、新层在 0.75 时都该是半可见的过渡态。
        assert!(nav_swap_out(0.25) > 0.0 && nav_swap_out(0.25) < 1.0);
        assert!(nav_swap_in(0.75) > 0.0 && nav_swap_in(0.75) < 1.0);
        // 越界夹住，不会算出负的不透明度。
        assert_eq!(nav_swap_out(-1.0), 1.0);
        assert_eq!(nav_swap_out(2.0), 0.0);
        assert_eq!(nav_swap_in(-1.0), 0.0);
        assert_eq!(nav_swap_in(2.0), 1.0);
    }

    /// 把换层真画一遍：前半程只画旧层（半透明），正中间两层都不画，
    /// 后半程只画新层（半透明），到位后只剩新层且完全不透明。
    #[test]
    fn the_nav_layers_paint_only_the_fading_one_at_a_time() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(300.0, 300.0));
        let home = Rect::from_min_size(Pos2::ZERO, Vec2::new(126.0, 300.0));
        let old_marker = Color32::from_rgb(0x11, 0x22, 0x33);
        let new_marker = Color32::from_rgb(0x44, 0x55, 0x66);
        let old_rect = Rect::from_min_size(Pos2::new(10.0, 20.0), Vec2::new(40.0, 12.0));
        let new_rect = Rect::from_min_size(Pos2::new(10.0, 60.0), Vec2::new(40.0, 12.0));
        let painted = |progress: f32| -> (Option<Color32>, Option<Color32>) {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    nav_layer(ui, home, false, progress, |ui| {
                        ui.painter().rect_filled(old_rect, 0.0, old_marker);
                    });
                    nav_layer(ui, home, true, progress, |ui| {
                        ui.painter().rect_filled(new_rect, 0.0, new_marker);
                    });
                },
            );
            out.textures_delta.clear();
            fn collect(shape: &egui::epaint::Shape, out: &mut Vec<(Rect, Color32)>) {
                match shape {
                    egui::epaint::Shape::Rect(r) => out.push((r.rect, r.fill)),
                    egui::epaint::Shape::Vec(items) => {
                        for item in items {
                            collect(item, out);
                        }
                    }
                    _ => {}
                }
            }
            let mut rects = Vec::new();
            for shape in &out.shapes {
                collect(&shape.shape, &mut rects);
            }
            let fill = |want: Rect| rects.iter().find(|(r, _)| *r == want).map(|(_, f)| *f);
            (fill(old_rect), fill(new_rect))
        };

        // 前半程：旧层正在淡出，新层一个图形都没有。
        let (old, new) = painted(0.25);
        let old = old.expect("前半程该还看得见旧层");
        assert!(old.a() > 0 && old.a() < 255, "旧层该是半透明：{old:?}");
        assert!(new.is_none(), "前半程不该画出新层");
        // 正中间：旧层已淡完、新层还没开始，整栏没有字。
        let (old, new) = painted(0.5);
        assert!(old.is_none() && new.is_none(), "半程两层都该看不见");
        // 后半程：只有新层，半透明。
        let (old, new) = painted(0.75);
        assert!(old.is_none(), "后半程不该还留着旧层");
        let new = new.expect("后半程该看得见新层");
        assert!(new.a() > 0 && new.a() < 255, "新层该是半透明：{new:?}");
        // 到位：只剩完全不透明的原色新层。
        let (old, new) = painted(1.0);
        assert!(old.is_none());
        assert_eq!(new, Some(new_marker));
        // 起步：只有完全不透明的原色旧层。
        let (old, new) = painted(0.0);
        assert_eq!(old, Some(old_marker));
        assert!(new.is_none());
    }

    /// 选中底只纵向挪：横向尺寸、圆角位置都照目标那一行，不会跟着变形。
    #[test]
    fn the_highlight_keeps_the_row_width_and_follows_the_center() {
        let row = Rect::from_min_size(Pos2::new(10.0, 100.0), Vec2::new(126.0, 34.0));
        let block = nav_highlight_rect(row, row.center().y);
        assert_eq!(block, row, "动画走到目标时该和目标那一行完全重合");

        let midway = nav_highlight_rect(row, 40.0);
        assert_eq!(midway.center().y, 40.0, "纵向中线跟着动画走");
        assert_eq!(midway.center().x, row.center().x, "横向不挪");
        assert_eq!(midway.size(), row.size(), "尺寸不变，看着才是同一块底在动");
    }

    /// 账户页左栏：底板始终实心、按给定宽度铺开；淡的只是内容（返回键、页签）。
    /// 文字全透明时内容一个图形都不画，底板仍在。
    #[test]
    fn the_account_page_nav_keeps_its_panel_solid_and_fades_only_the_content() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(900.0, 600.0));
        let bounds = Rect::from_min_size(Pos2::ZERO, Vec2::new(146.0, 600.0));
        let marker_rect = Rect::from_min_size(Pos2::new(20.0, 30.0), Vec2::new(40.0, 20.0));
        let marker = Color32::from_rgb(0xAA, 0x55, 0xEE);
        let painted = |alpha: f32| -> (Option<Rect>, Option<Color32>) {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    account_page_nav(ui, bounds, alpha, |ui| {
                        ui.painter().rect_filled(marker_rect, 0.0, marker);
                    });
                },
            );
            out.textures_delta.clear();
            fn collect(shape: &egui::epaint::Shape, out: &mut Vec<(Rect, Color32)>) {
                match shape {
                    egui::epaint::Shape::Rect(r) => out.push((r.rect, r.fill)),
                    egui::epaint::Shape::Vec(items) => {
                        for item in items {
                            collect(item, out);
                        }
                    }
                    _ => {}
                }
            }
            let mut rects = Vec::new();
            for shape in &out.shapes {
                collect(&shape.shape, &mut rects);
            }
            let panel_rect = rects
                .iter()
                .find(|(_, fill)| *fill == panel())
                .map(|(rect, _)| *rect);
            let marker_fill = rects
                .iter()
                .find(|(rect, _)| *rect == marker_rect)
                .map(|(_, fill)| *fill);
            (panel_rect, marker_fill)
        };

        // 半透明：底板仍是完全不透明的 panel 色、正好铺满 146 宽的栏；
        // 内容被乘了不透明度，颜色变淡。
        let (panel_rect, marker_fill) = painted(0.5);
        assert_eq!(panel_rect, Some(bounds), "底板该按这一帧的宽度实心铺出来");
        let half = marker_fill.expect("半透明时该还画得出内容");
        assert_ne!(half, marker, "内容该被乘上不透明度");
        assert_eq!(half.a(), 128, "一半的不透明度该落在半透明上");
        // 完全透明：内容一个图形都不画（既看不见也点不到），底板原样还在。
        let (panel_rect, marker_fill) = painted(0.0);
        assert_eq!(panel_rect, Some(bounds), "文字看不见时底板也不能消失");
        assert!(marker_fill.is_none(), "全透明时不该画出内容");
        // 完全不透明：内容原样。
        let (panel_rect, marker_fill) = painted(1.0);
        assert_eq!(panel_rect, Some(bounds));
        assert_eq!(marker_fill, Some(marker));
    }

    /// 页头从上面起步，最后正好落在原位。
    #[test]
    fn the_header_starts_above_and_lands_in_place() {
        assert_eq!(card_drop_offset(0.0), CARD_DROP_PX);
        assert_eq!(card_drop_offset(1.0), 0.0);
        // 越界也夹住：中途改主意或掉一帧，都不该把它甩出屏幕。
        assert_eq!(card_drop_offset(1.6), 0.0);
        assert_eq!(card_drop_offset(-0.4), CARD_DROP_PX);
    }

    /// 只往下走，不回头，而且每一步落的距离都一样（线性）。
    ///
    /// 缓出的话中途会先慢后快，两帧之间挪得不一样多，看着像在加速往下砸；
    /// 页头要的是匀速滑下来。
    #[test]
    fn the_header_only_ever_moves_down_and_evenly() {
        let mut previous = card_drop_offset(0.0);
        let first = card_drop_offset(1.0 / 20.0) - previous;
        for step in 1..=20 {
            let here = card_drop_offset(step as f32 / 20.0);
            assert!(
                here <= previous + f32::EPSILON,
                "第 {} 步反而往回走了：{} > {}",
                step,
                here,
                previous
            );
            let stride = (previous - here).abs();
            assert!(
                (stride - first.abs()).abs() < 1e-4,
                "第 {} 步跨了 {}，第一步才 {}：不是匀速",
                step,
                stride,
                first
            );
            previous = here;
        }
    }

    /// 页头从起步到落位：中段在中间，末尾归零，结束后不再有进度。
    #[test]
    fn the_header_drops_in_one_motion() {
        let at = |secs: f32| Some(secs);
        // 起步那一刻在最上头。
        assert_eq!(drop_progress(at(0.0)), Some(0.0));
        // 半程落在半路。
        let half = drop_progress(at(HEAD_DROP_SECS / 2.0)).expect("该在播");
        assert!((half - 0.5).abs() < 1e-3, "半程进度是 {}", half);
        // 走完停在 1。
        assert_eq!(drop_progress(at(HEAD_DROP_SECS)), Some(1.0));
        // 再往后还是 1（超出去的部分夹住），而不是绕回起点。
        assert_eq!(drop_progress(at(9.0)), Some(1.0));
        // 动画关着（None）时整段不播。
        assert_eq!(drop_progress(None), None);
    }

    /// 页头只有一层：整套动画的时间就是它自己落下来那一段。
    #[test]
    fn the_header_has_a_single_beat() {
        assert_eq!(HEAD_TOTAL_SECS, HEAD_DROP_SECS);
        let ctx = egui::Context::default();
        // 刚起跑：还在播，时间戳留着，下一帧继续推进。
        let mut slot = Some(Clock::new());
        assert!(head_elapsed(&mut slot, true, &ctx).is_some());
        assert!(slot.is_some());
        // 动画关掉时立刻收尾（画在最终位置上）。
        assert_eq!(head_elapsed(&mut slot, false, &ctx), None);
        assert!(slot.is_none());
    }

    /// 把一帧里嵌套的图形摊平，只挑矩形出来（卡片底、卡上的内容都是矩形）。
    fn flatten_rects(shape: &Shape, out: &mut Vec<(Rect, Color32)>) {
        match shape {
            Shape::Rect(r) => out.push((r.rect, r.fill)),
            Shape::Vec(items) => {
                for item in items {
                    flatten_rects(item, out);
                }
            }
            _ => {}
        }
    }

    /// 页头卡片落下来的时候，卡片底和卡上的字吃的是同一个位移。
    ///
    /// 两段各走各的话，字会在卡片底上自己滑一下 —— 这是这套动画最容易写错的地方。
    #[test]
    fn the_card_and_whats_on_it_fall_together() {
        let ctx = egui::Context::default();
        let marker = Color32::from_rgb(0xAA, 0x55, 0xEE);

        /// 跑一帧，返回（卡片底, 卡上那块已知颜色的矩形）。
        fn painted(ctx: &egui::Context, progress: Option<f32>, marker: Color32) -> (Rect, Rect) {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 300.0))),
                    ..Default::default()
                },
                |ui| {
                    card_drop(ui, progress, |ui| {
                        let here = Rect::from_min_size(ui.cursor().min, Vec2::new(120.0, 24.0));
                        ui.painter().rect_filled(here, 0.0, marker);
                        ui.allocate_space(Vec2::new(120.0, 24.0));
                    });
                },
            );
            out.textures_delta.clear();
            // 整帧是嵌套的：一层 Shape::Vec 里装着阴影和卡片底。
            let mut rects = Vec::new();
            for shape in &out.shapes {
                flatten_rects(&shape.shape, &mut rects);
            }
            let card = rects
                .iter()
                .find(|(rect, fill)| *fill == card_fill() && rect.is_positive())
                .map(|(rect, _)| *rect)
                .expect("该画出卡片底");
            let inside = rects
                .iter()
                .find(|(_, fill)| *fill == marker)
                .map(|(rect, _)| *rect)
                .expect("该画出卡上的内容");
            (card, inside)
        }

        let (settled_card, settled_inside) = painted(&ctx, None, marker);
        let (dropped_card, dropped_inside) = painted(&ctx, Some(0.0), marker);

        // 起步那一刻整张卡还停在目标位置上方整整一段。
        assert!(
            (settled_card.top() - dropped_card.top() - CARD_DROP_PX).abs() < 0.5,
            "卡片没挪到该在的地方：{:?} → {:?}",
            dropped_card,
            settled_card
        );
        // 卡上的东西跟着一起挪，一个像素都不差。
        assert!(
            ((settled_inside.top() - dropped_inside.top())
                - (settled_card.top() - dropped_card.top()))
            .abs()
                < 0.5,
            "字和卡片底的位移不一样：卡 {:?} → {:?}，字 {:?} → {:?}",
            dropped_card,
            settled_card,
            dropped_inside,
            settled_inside
        );
        // 尺寸一帧都不变：只挪位置，看着才是同一块底在往下走。
        assert_eq!(settled_card.size(), dropped_card.size());
    }

    /// 落下来的卡片自己把宽度定成整行，调用方只管往里画。
    #[test]
    fn a_dropped_card_still_fills_the_row() {
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 300.0))),
                ..Default::default()
            },
            |ui| {
                card_drop(ui, Some(0.4), |ui| {
                    ui.label("目录列表");
                });
            },
        );
        out.textures_delta.clear();
        let mut rects = Vec::new();
        for shape in &out.shapes {
            flatten_rects(&shape.shape, &mut rects);
        }
        let card = rects
            .iter()
            .find(|(rect, fill)| *fill == card_fill() && rect.is_positive())
            .map(|(rect, _)| *rect)
            .expect("该画出卡片底");
        // 400 宽的窗口里卡片就是整行：调用方不必再自己 set_width。
        assert!(card.width() > 300.0, "卡片没铺满整行：{:?}", card);
        // 进度 0.4 时整张卡还停在目标位置上方，差的距离正好是剩下的六成。
        let expected = card_drop_offset(0.4);
        assert!(
            (card.top() + expected).abs() < 0.6,
            "卡片位移不对：{:?}，该在上方 {}",
            card,
            expected
        );
    }

    /// 占位卡从下面一点冒上来：卡底和卡上的东西一起挪，尺寸一帧都不变。
    #[test]
    fn a_loading_card_rises_from_below() {
        let ctx = egui::Context::default();
        let marker = Color32::from_rgb(0x33, 0xCC, 0x88);

        /// 跑一帧，返回（卡片底, 卡片底的颜色, 卡上那块已知颜色的矩形）。
        fn painted(
            ctx: &egui::Context,
            progress: Option<f32>,
            marker: Color32,
        ) -> (Rect, Color32, Rect) {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 300.0))),
                    ..Default::default()
                },
                |ui| {
                    card_in(ui, progress, |ui| {
                        card().show(ui, |ui| {
                            let here = Rect::from_min_size(ui.cursor().min, Vec2::new(120.0, 24.0));
                            ui.painter().rect_filled(here, 0.0, marker);
                            ui.allocate_space(Vec2::new(120.0, 24.0));
                        });
                    });
                },
            );
            out.textures_delta.clear();
            let mut rects = Vec::new();
            for shape in &out.shapes {
                flatten_rects(&shape.shape, &mut rects);
            }
            // 起步那帧整块是透明的，按颜色找不着；按大小找 —— 卡片底是这一帧
            // 面积最大的矩形，卡上那块是 120x24 那一块。
            let (card, fill) = rects
                .iter()
                .filter(|(rect, _)| rect.is_positive())
                .max_by(|a, b| {
                    (a.0.width() * a.0.height())
                        .partial_cmp(&(b.0.width() * b.0.height()))
                        .expect("尺寸该是有限值")
                })
                .copied()
                .expect("该画出卡片底");
            let inside = rects
                .iter()
                .find(|(rect, _)| {
                    (rect.width() - 120.0).abs() < 0.5 && (rect.height() - 24.0).abs() < 0.5
                })
                .map(|(rect, _)| *rect)
                .expect("该画出卡上的内容");
            (card, fill, inside)
        }

        let (settled_card, settled_fill, settled_inside) = painted(&ctx, None, marker);
        // 取半程：起点那一帧整块是全透明的，epaint 会把它整个略过，量不出位置。
        let (mid_card, mid_fill, mid_inside) = painted(&ctx, Some(0.5), marker);

        // 半程时整张卡还停在目标位置下方半个步子（往上是负 y）。
        let want = card_in_offset(0.5);
        assert!(
            (mid_card.top() - settled_card.top() - want).abs() < 0.5,
            "卡片没挪到该在的地方：{:?} → {:?}，该差 {}",
            mid_card,
            settled_card,
            want
        );
        // 而且是往上走：起步那一帧一定比落定后低。
        assert!(mid_card.top() > settled_card.top(), "卡片该从下面升上来");
        // 卡上的东西跟着一起挪，一个像素都不差。
        assert!(
            ((settled_inside.top() - mid_inside.top()) - (settled_card.top() - mid_card.top()))
                .abs()
                < 0.5,
            "字和卡片底的位移不一样：卡 {:?} → {:?}，字 {:?} → {:?}",
            mid_card,
            settled_card,
            mid_inside,
            settled_inside
        );
        // 尺寸不变：只挪位置，看着才是同一块底在往上冒。
        assert_eq!(settled_card.size(), mid_card.size());
        // 半程时整块淡着一半：卡底和卡上的字用的是同一个不透明度。
        assert_eq!(settled_fill, card_fill());
        assert!(
            (mid_fill.a() as i32 - card_fill().a() as i32 / 2).abs() <= 2,
            "半程该淡掉一半，实测 {:?}",
            mid_fill
        );
    }

    /// 占位卡的时间轴：匀速往上走，播完就收，动画关掉时一帧都不播。
    #[test]
    fn a_loading_card_settles_on_its_own_clock() {
        assert_eq!(card_in_offset(0.0), CARD_IN_PX);
        assert_eq!(card_in_offset(1.0), 0.0);
        // 越界也夹住，不会反过来往回走。
        assert_eq!(card_in_offset(1.6), 0.0);
        assert_eq!(card_in_offset(-0.4), CARD_IN_PX);
        // 匀速：每一步挪的距离都一样。
        let step = card_in_offset(0.0) - card_in_offset(0.1);
        for i in 1..10 {
            let here = card_in_offset(i as f32 / 10.0) - card_in_offset((i + 1) as f32 / 10.0);
            assert!(
                (here - step).abs() < 1e-4,
                "第 {i} 步挪了 {here}，其余是 {step}"
            );
        }

        let ctx = egui::Context::default();
        // 刚起跑：在播，时间戳留着。
        let mut slot = Some(Clock::new());
        assert!(card_in_progress(&mut slot, true, &ctx).is_some());
        assert!(slot.is_some());
        // 动画关掉：立刻收尾，画在最终位置上。
        assert_eq!(card_in_progress(&mut slot, false, &ctx), None);
        assert!(slot.is_none());
    }

    /// 列表的起步点排在页头之后：延迟没走完时停在 0，而不是当场跳到终点。
    #[test]
    fn the_list_waits_for_the_header() {
        let ctx = egui::Context::default();
        let mut slot = Some(Clock::new());
        // 刚起跑：延迟还没过，进度是 0（所有行透明地停在起点）。
        assert_eq!(
            row_reveal_elapsed(&mut slot, true, &ctx, ROW_REVEAL_DELAY),
            Some(0.0)
        );
        // 时间戳还在，说明它没有把自己收掉、下一帧还会继续推进。
        assert!(slot.is_some());
        // 关掉动画时立刻收尾。
        let mut slot = Some(Clock::new());
        assert_eq!(row_reveal_elapsed(&mut slot, false, &ctx, 0.0), None);
        assert!(slot.is_none());
    }

    /// 内容没超出、压根滚不动时两头都不蒙：静态列表本来就完整。
    #[test]
    fn a_list_that_fits_is_left_alone() {
        assert_eq!(scroll_fade_alphas(0.0, 0.0), (0.0, 0.0));
        // 差半个像素以内也不算能滚（浮点余数会造出这种假溢出）。
        assert_eq!(scroll_fade_alphas(0.4, 0.0), (0.0, 0.0));
    }

    /// 停在最上面时，上沿是列表真正的开头，不该蒙；下沿则该蒙实。
    #[test]
    fn the_top_edge_is_clear_at_the_very_top() {
        let (top, bottom) = scroll_fade_alphas(400.0, 0.0);
        assert_eq!(top, 0.0);
        assert_eq!(bottom, 1.0);
    }

    /// 滚到最底下时反过来：下沿是结尾，蒙实的是上沿。
    #[test]
    fn the_bottom_edge_is_clear_at_the_very_end() {
        let (top, bottom) = scroll_fade_alphas(400.0, 400.0);
        assert_eq!(top, 1.0);
        assert_eq!(bottom, 0.0);
    }

    /// 滚到中间时两头都实心，遮罩只在各自那段 SCROLL_FADE_PX 里过渡。
    #[test]
    fn the_mask_only_climbs_inside_its_own_band() {
        let overflow = 400.0;
        // 刚往下挪一点点：上沿还几乎透明，下沿已经全实。
        let (top, bottom) = scroll_fade_alphas(overflow, SCROLL_FADE_PX / 2.0);
        assert!((top - 0.5).abs() < 1e-6, "上沿应当是半透明，实际 {top}");
        assert_eq!(bottom, 1.0);
        // 走完一整段之后不再变：中间是纯实心，不会越滚越黑。
        let (top, bottom) = scroll_fade_alphas(overflow, SCROLL_FADE_PX * 3.0);
        assert_eq!(top, 1.0);
        assert_eq!(bottom, 1.0);
    }

    /// 滚过头 / 越界时钳住，别让遮罩反向跑。
    #[test]
    fn the_mask_never_goes_past_its_two_ends() {
        let (top, bottom) = scroll_fade_alphas(400.0, -20.0);
        assert_eq!(top, 0.0);
        assert_eq!(bottom, 1.0);
        let (top, bottom) = scroll_fade_alphas(400.0, 9999.0);
        assert_eq!(top, 1.0);
        assert_eq!(bottom, 0.0);
    }

    /// 滚动条该长在内容外面：基准往外推一整条。
    ///
    /// egui 的浮动条子是拿内容右沿往左长的，不推这一下，条子一悬停就横在
    /// 卡片最右那枚开关上。现在这由 `install` 全局定好，`ScrollArea` 不必
    /// 各自再推。
    #[test]
    fn the_scroll_bar_grows_outside_the_content() {
        let _guard = SWITCH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        let ctx = egui::Context::default();
        install(&ctx, aicraft_core::settings::ThemeColor::default());
        let mut margin = 0.0;
        let mut bar = 0.0;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            bar = ui.spacing().scroll.bar_width;
            margin = ui.spacing().scroll.bar_outer_margin;
        });
        out.textures_delta.clear();

        assert!(bar > 0.0, "条子得有宽度，实际 {bar}");
        let outside = bar + 2.0;
        assert!(
            (margin + outside).abs() < 0.01,
            "基准该往外推 {outside}，实际 {margin}"
        );
    }

    /// 装完主题之后，全局默认的滚动条外展量就是 12 像素。
    ///
    /// 所有没写例外的 `ScrollArea` 都吃这个默认值：少一像素就压内容，
    /// 多一像素就伸得太远。
    #[test]
    fn installing_the_theme_makes_scroll_bars_grow_outside() {
        let _guard = SWITCH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        let ctx = egui::Context::default();
        install(&ctx, aicraft_core::settings::ThemeColor::default());
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let scroll = ui.spacing().scroll;
            assert!(scroll.bar_width > 0.0, "条子得有宽度，实际 {}", scroll.bar_width);
            assert!(
                (scroll.bar_outer_margin + 12.0).abs() < 0.01,
                "装完主题后默认该外推 12，实际 {}",
                scroll.bar_outer_margin
            );
        });
        out.textures_delta.clear();
    }

    /// 悬停时条子真的画在内容右边，不是压在卡片上。
    ///
    /// 上面那条只量了「基准推了多少」，可条子会不会被别处的裁剪框切回来、
    /// 会不会画到内容里去，只有真跑一帧、把画出来的矩形摊开看才算数。
    /// 指针停在内容右沿外面：条子悬停到最宽（`bar_width`），整条都在右边。
    #[test]
    fn the_visible_bar_is_painted_outside_the_content() {
        let _guard = SWITCH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let ctx = egui::Context::default();
        install(&ctx, aicraft_core::settings::ThemeColor::default());
        // 内容只占左边 400：右边留出条子伸出去的那一条，指针也能停在那儿。
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(460.0, 320.0));
        let mut content_right = 0.0_f32;
        let mut bars: Vec<(Rect, Color32)> = Vec::new();
        for frame in 0..10 {
            // 条子该长在内容右沿外面：指针就往那儿停。
            let pointer = Pos2::new(content_right + 6.0, 150.0);
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(frame as f64 * 0.3),
                    events: vec![egui::Event::PointerMoved(pointer)],
                    ..Default::default()
                },
                |ui| {
                    ui.set_max_width(400.0);
                    // 不收缩：不然内容窄，ScrollArea 会把内框收成内容的宽度，
                    // 条子就贴到文字边上了 —— 那是测试的假象，不是 app 里的样子。
                    let list = egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            for row in 0..40 {
                                ui.label(format!("第 {row} 行"));
                            }
                        });
                    content_right = list.inner_rect.max.x;
                },
            );
            out.textures_delta.clear();
            // 裁剪框外的部分根本不会出现在屏幕上：先按裁剪框切一遍，
            // 剩下的才是真看得见的。条子若被切光，这里就一条都不剩。
            bars = Vec::new();
            for clipped in &out.shapes {
                let mut rects = Vec::new();
                flatten_rects(&clipped.shape, &mut rects);
                for (rect, fill) in rects {
                    let visible = rect.intersect(clipped.clip_rect);
                    if visible.is_positive()
                        && visible.left() >= content_right - 0.01
                        && visible.height() > 20.0
                    {
                        bars.push((visible, fill));
                    }
                }
            }
        }
        assert!(content_right > 0.0, "这一帧没量到内容右沿");
        let (bar, _) = bars
            .iter()
            .max_by(|a, b| a.0.width().total_cmp(&b.0.width()))
            .unwrap_or_else(|| panic!("没画滚动条；内容右沿在 {content_right}"));
        assert!(
            (bar.width() - 10.0).abs() < 0.6,
            "悬停时该长到 10 宽，实际 {}",
            bar.width()
        );
        assert!(
            bar.left() >= content_right - 0.01,
            "条子压到内容上了：左边 {}，内容右沿 {content_right}",
            bar.left()
        );
    }

    /// 无头跑一帧下拉框，返回按钮矩形。`time` 用来推进动画。
    fn run_combo(ctx: &egui::Context, time: f64, events: Vec<egui::Event>) -> (Rect, Id) {
        let mut rect = Rect::NOTHING;
        let mut popup_id = Id::NULL;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 300.0))),
                time: Some(time),
                events,
                ..Default::default()
            },
            |ui| {
                let mut picked = 0;
                let resp = combo(ui, "test-combo", "选项", 120.0, |ui| {
                    ui.selectable_value(&mut picked, 1, "一");
                    ui.selectable_value(&mut picked, 2, "二");
                });
                rect = resp.rect;
                popup_id = ui.make_persistent_id("test-combo").with("combo-popup");
            },
        );
        out.textures_delta.clear();
        (rect, popup_id)
    }

    /// 点开下拉框并跑到动画结束，返回按钮矩形、浮层矩形与最后一次的输出。
    fn run_combo_open(ctx: &egui::Context) -> (Rect, Rect, egui::FullOutput) {
        let mut time = 0.0_f64;
        let (rect, popup_id) = run_combo(ctx, time, Vec::new());
        let center = rect.center();
        let click = |pos: Pos2, pressed: bool| {
            let mut events = vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }];
            if pressed {
                events.insert(0, egui::Event::PointerMoved(pos));
            }
            events
        };
        time += 0.016;
        run_combo(ctx, time, click(center, true));
        time += 0.016;
        run_combo(ctx, time, click(center, false));
        for _ in 0..30 {
            time += 0.016;
            run_combo(ctx, time, Vec::new());
        }
        time += 0.016;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 300.0))),
                time: Some(time),
                ..Default::default()
            },
            |ui| {
                let mut picked = 0;
                combo(ui, "test-combo", "选项", 120.0, |ui| {
                    ui.selectable_value(&mut picked, 1, "一");
                    ui.selectable_value(&mut picked, 2, "二");
                });
            },
        );
        let popup = ctx
            .memory(|m| m.area_rect(popup_id))
            .expect("点开了就该有浮层");
        out.textures_delta.clear();
        (rect, popup, out)
    }

    /// 展开时按钮下沿、浮层上沿都不该有圆角：两块拼成一条直线，
    /// 才像同一个控件拉出来的，各自留圆角就在接缝处露出两个东西。
    #[test]
    fn the_button_and_the_popup_meet_without_round_corners() {
        let ctx = egui::Context::default();
        let (button, popup, out) = run_combo_open(&ctx);

        // Frame::popup 有阴影，会画成 Shape::Vec([阴影, 底])，得拆开看。
        fn rects(shape: &Shape, out: &mut Vec<egui::epaint::RectShape>) {
            match shape {
                Shape::Rect(r) => out.push(r.clone()),
                Shape::Vec(v) => {
                    for s in v {
                        rects(s, out);
                    }
                }
                _ => {}
            }
        }
        let mut all = Vec::new();
        for clipped in &out.shapes {
            rects(&clipped.shape, &mut all);
        }

        let mut button_shape = None;
        let mut popup_shape = None;
        for r in &all {
            if (r.rect.center() - button.center()).length() < 2.0 {
                button_shape = Some(r.corner_radius);
            } else if (r.rect.top() - popup.top()).abs() < 3.0
                && (r.rect.left() - popup.left()).abs() < 3.0
            {
                popup_shape = Some(r.corner_radius);
            }
        }

        let button_corner = button_shape.expect("按钮得画出来");
        assert_eq!(
            (button_corner.sw, button_corner.se),
            (0, 0),
            "展开时按钮下沿该是直角，实际 {:?}",
            button_corner
        );
        assert!(
            button_corner.nw > 0 && button_corner.ne > 0,
            "上沿两个角还是圆的，{:?}",
            button_corner
        );

        let popup_corner = popup_shape.expect("浮层得画出来");
        assert_eq!(
            (popup_corner.nw, popup_corner.ne),
            (0, 0),
            "浮层上沿该是直角，实际 {:?}",
            popup_corner
        );
        assert!(
            popup_corner.sw > 0 && popup_corner.se > 0,
            "下沿两个角还是圆的，{:?}",
            popup_corner
        );
    }

    /// 收起途中接缝两侧得一直削着，等浮层真的收没了才一起圆回来。
    ///
    /// 浮层在往上收的那几帧里还挂在按钮下面，上沿又是被裁剪线切出来的一条直边。
    /// 这时候按钮要是先圆回去，圆角两侧就翘出两枚小三角、中间横着一条方角白边，
    /// 看着像两张纸错着叠在一起。
    #[test]
    fn the_seam_stays_square_while_the_popup_is_still_going_back() {
        // 纯函数这一层先钉死：不削的时候四角原样返回，削的时候只动上沿。
        let base = CornerRadius::same(RADIUS_CONTROL);
        let round = popup_corner_radius(false, false, base);
        let r = RADIUS_CONTROL;
        assert_eq!(
            (round.nw, round.ne, round.sw, round.se),
            (r, r, r, r),
            "不削的时候四角都该是圆的，实际 {:?}",
            round
        );
        let squared = popup_corner_radius(true, false, base);
        assert_eq!(
            (squared.nw, squared.ne, squared.sw, squared.se),
            (0, 0, r, r),
            "削的时候只动上沿两个角，实际 {:?}",
            squared
        );

        // 再看真画出来的形状：点开、跑完动画、再点一下收起，然后在收起途中
        // 同时盯住浮层的上沿和按钮的下沿 —— 两边都不该有圆角。
        let ctx = egui::Context::default();
        let (rect, _popup, _out) = run_combo_open(&ctx);
        let center = rect.center();
        let mut time = 5.0_f64;
        let mut seen: Vec<egui::epaint::RectShape> = Vec::new();

        // 一帧里画出来的矩形都摊平收进来：按钮、浮层底板、还有一堆小装饰。
        fn rects(shape: &Shape, out: &mut Vec<egui::epaint::RectShape>) {
            match shape {
                Shape::Rect(r) => out.push(r.clone()),
                Shape::Vec(v) => {
                    for s in v {
                        rects(s, out);
                    }
                }
                _ => {}
            }
        }

        for step in 0..8 {
            time += 0.016;
            let events = match step {
                0 => vec![
                    egui::Event::PointerMoved(center),
                    egui::Event::PointerButton {
                        pos: center,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                1 => vec![egui::Event::PointerButton {
                    pos: center,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                _ => Vec::new(),
            };
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 300.0))),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let mut picked = 0;
                    combo(ui, "test-combo", "选项", 120.0, |ui| {
                        ui.selectable_value(&mut picked, 1, "一");
                        ui.selectable_value(&mut picked, 2, "二");
                    });
                },
            );
            out.textures_delta.clear();

            let mut all = Vec::new();
            for clipped in &out.shapes {
                rects(&clipped.shape, &mut all);
            }
            // 浮层比按钮高得多，靠高度把两者分出来；收起途中它还在往上滑，
            // 所以只能认「比按钮高一截」这一条。
            let popup: Vec<_> = all
                .iter()
                .filter(|r| r.rect.height() > 40.0 && r.rect.width() > 100.0)
                .cloned()
                .collect();
            if popup.is_empty() {
                // 浮层已经收没了，这一帧不该再管按钮的角。
                continue;
            }

            // 按钮是不动的，直接按它这一帧该待的位置认回来。
            let button = all.iter().find(|r| {
                (r.rect.min - rect.min).length() < 1.5 && (r.rect.max - rect.max).length() < 1.5
            });
            if let Some(button) = button {
                assert_eq!(
                    (button.corner_radius.sw, button.corner_radius.se),
                    (0, 0),
                    "浮层还挂着的时候按钮下沿也得削着，实际 {:?} rect={:?}",
                    button.corner_radius,
                    button.rect
                );
            }
            seen.extend(popup);
        }

        assert!(!seen.is_empty(), "收起途中总该还看得见浮层");
        for r in &seen {
            assert_eq!(
                (r.corner_radius.nw, r.corner_radius.ne),
                (0, 0),
                "收起途中浮层上沿还得削着，实际 {:?} rect={:?}",
                r.corner_radius,
                r.rect
            );
        }

        // 收干净之后再走几帧，按钮得把四个角还回来 —— 一直直着就是修过头了。
        let mut settled = None;
        for _ in 0..8 {
            time += 0.016;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 300.0))),
                    time: Some(time),
                    ..Default::default()
                },
                |ui| {
                    let mut picked = 0;
                    combo(ui, "test-combo", "选项", 120.0, |ui| {
                        ui.selectable_value(&mut picked, 1, "一");
                        ui.selectable_value(&mut picked, 2, "二");
                    });
                },
            );
            out.textures_delta.clear();
            let mut all = Vec::new();
            for clipped in &out.shapes {
                rects(&clipped.shape, &mut all);
            }
            settled = all.iter().find(|r| {
                (r.rect.min - rect.min).length() < 1.5 && (r.rect.max - rect.max).length() < 1.5
            }).cloned();
        }
        let settled = settled.expect("按钮一直都在");
        assert!(
            settled.corner_radius.sw > 0 && settled.corner_radius.se > 0,
            "收完之后按钮下沿得圆回来，实际 {:?}",
            settled.corner_radius
        );
    }

    /// 按钮下面放不下时，浮层得翻到上方去，而不是被窗口挤着硬顶上去。
    #[test]
    fn a_combo_at_the_bottom_edge_flips_up() {
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 300.0));
        // 贴着底边：下面只剩 20px，放不下 200px 的菜单，上面还有 240px。
        let low = Rect::from_min_size(Pos2::new(10.0, 260.0), Vec2::new(120.0, 24.0));
        assert!(flip_up(low, screen, 200.0), "底下放不下就该翻上去");
        // 页面中段：下面放得下，老老实实往下弹。
        let mid = Rect::from_min_size(Pos2::new(10.0, 60.0), Vec2::new(120.0, 24.0));
        assert!(!flip_up(mid, screen, 200.0), "下面放得下就别翻");
        // 上下一样高（正中）：翻上去也不多一块地方，就别翻。
        let middle = Rect::from_min_size(Pos2::new(10.0, 138.0), Vec2::new(120.0, 24.0));
        assert!(!flip_up(middle, screen, 200.0), "翻上去也不赚时别翻");
    }

    /// 真把下拉框摆到窗口底边上跑一遍：浮层得整个落在按钮上方，不越出窗口。
    #[test]
    fn a_combo_near_the_bottom_grows_upwards() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 300.0));
        let mut time = 0.0_f64;
        // 每帧都重新摆一遍按钮（egui 的布局不跨帧记），再把按钮矩形带出来。
        let frame = |time: f64, events: Vec<egui::Event>| {
            let mut at = Rect::NOTHING;
            let mut id = Id::NULL;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    // 把按钮顶到窗口底边：下面只剩二十来个像素。
                    let room = ui.available_height();
                    ui.add_space((room - 40.0).max(0.0));
                    let mut picked = 0;
                    let resp = combo(ui, "bottom-combo", "20", 120.0, |ui| {
                        for n in [5, 10, 15, 20, 50, 100] {
                            ui.selectable_value(&mut picked, n, n.to_string());
                        }
                    });
                    at = resp.rect;
                    id = ui.make_persistent_id("bottom-combo").with("combo-popup");
                },
            );
            // 无头环境没人收纹理增量，不主动清掉会 panic。
            out.textures_delta.clear();
            (at, id)
        };
        let (rect, popup_id) = frame(time, Vec::new());
        let center = rect.center();
        time += 0.016;
        frame(
            time,
            vec![
                egui::Event::PointerMoved(center),
                egui::Event::PointerButton {
                    pos: center,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        time += 0.016;
        frame(
            time,
            vec![egui::Event::PointerButton {
                pos: center,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        for _ in 0..25 {
            time += 0.016;
            frame(time, Vec::new());
        }
        let popup = ctx.memory(|m| m.area_rect(popup_id)).expect("该有浮层");
        assert!(
            popup.bottom() <= rect.top() + 1.0,
            "浮层该整个落在按钮上方，按钮顶 {} 浮层底 {}",
            rect.top(),
            popup.bottom()
        );
        assert!(
            popup.top() >= screen.top() - 1.0,
            "翻上去也不能顶出窗口，浮层顶 {}",
            popup.top()
        );
    }

    /// 翻上去时，按钮削平的是**上沿**两个角 —— 接缝换到上面去了。
    ///
    /// 早先按钮不看方向、一律削下沿，翻上去时上沿还圆着，接缝处就露出一道
    /// 月牙形的缺口，看着像浮层和按钮各是各的。
    #[test]
    fn a_flipped_combo_squares_its_top_edge() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 300.0));
        let mut frames: Vec<egui::FullOutput> = Vec::new();
        let mut time = 0.0_f64;
        let mut step = |time: f64, events: Vec<egui::Event>| {
            let mut rect = Rect::NOTHING;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let room = ui.available_height();
                    ui.add_space((room - 40.0).max(0.0));
                    let mut picked = 0;
                    let resp = combo(ui, "top-combo", "20", 120.0, |ui| {
                        for n in [5, 10, 15, 20, 50, 100] {
                            ui.selectable_value(&mut picked, n, n.to_string());
                        }
                    });
                    rect = resp.rect;
                },
            );
            out.textures_delta.clear();
            frames.push(out);
            rect
        };
        let rect = step(time, Vec::new());
        let center = rect.center();
        time += 0.016;
        step(
            time,
            vec![
                egui::Event::PointerMoved(center),
                egui::Event::PointerButton {
                    pos: center,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        time += 0.016;
        step(
            time,
            vec![egui::Event::PointerButton {
                pos: center,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        for _ in 0..25 {
            time += 0.016;
            step(time, Vec::new());
        }

        // 从最后几帧里挑出按钮那一块：中心对得上、宽高也和按钮一致。
        fn rects(shape: &Shape, out: &mut Vec<egui::epaint::RectShape>) {
            match shape {
                Shape::Rect(r) => out.push(r.clone()),
                Shape::Vec(v) => {
                    for s in v {
                        rects(s, out);
                    }
                }
                _ => {}
            }
        }
        let mut all = Vec::new();
        for clipped in &frames.last().unwrap().shapes {
            rects(&clipped.shape, &mut all);
        }
        let button = all
            .iter()
            .find(|r| (r.rect.center() - rect.center()).length() < 1.5)
            .expect("按钮得画出来");
        assert_eq!(
            (button.corner_radius.nw, button.corner_radius.ne),
            (0, 0),
            "翻上去时按钮上沿该是直角，实际 {:?}",
            button.corner_radius
        );
        assert!(
            button.corner_radius.sw > 0 && button.corner_radius.se > 0,
            "下沿该保持圆角，实际 {:?}",
            button.corner_radius
        );
    }

    /// 翻上去时，浮层贴的是按钮的**上沿**，削平的是下沿两个角。
    #[test]
    fn a_flipped_popup_meets_the_button_from_above() {
        let button = Rect::from_min_size(Pos2::new(10.0, 260.0), Vec2::new(120.0, 24.0));
        assert_eq!(Side::Above.seam(button), button.top());
        assert_eq!(Side::Below.seam(button), button.bottom());
        assert_eq!(Side::Above.pivot(), Align2::LEFT_BOTTOM);
        assert_eq!(Side::Below.pivot(), Align2::LEFT_TOP);

        let radius = CornerRadius::same(RADIUS_CONTROL);
        let above = popup_corner_radius(true, true, radius);
        assert_eq!((above.sw, above.se), (0, 0), "接缝在下沿");
        assert_eq!((above.nw, above.ne), (RADIUS_CONTROL, RADIUS_CONTROL));
        let below = popup_corner_radius(true, false, radius);
        assert_eq!((below.nw, below.ne), (0, 0), "接缝在上沿");
        // 收起途中两边都得保持削平，别圆回去。
        assert_eq!(popup_corner_radius(true, true, radius), above);
    }

    /// 点一下按钮就展开、点别处就收起 —— 这套开关逻辑是手写的，得自己验。
    #[test]
    fn the_combo_opens_on_a_click_and_closes_on_the_next_one() {
        let ctx = egui::Context::default();

        let (rect, area_id) = run_combo(&ctx, 0.0, Vec::new());
        assert!(ctx.memory(|m| m.area_rect(area_id)).is_none(), "还没点，不该有弹出层");

        // egui 的点击要跨两帧才认得出来：按下那一帧只登记，抬起时才判。
        let center = rect.center();
        let press = |pos: Pos2| {
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };
        let release = |pos: Pos2| {
            vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }]
        };

        run_combo(&ctx, 0.016, press(center));
        run_combo(&ctx, 0.032, release(center));
        assert!(ctx.memory(|m| m.area_rect(area_id)).is_some(), "点完该弹出来");

        // 不动鼠标：开着就该一直开着，不会自己收。
        let mut time = 0.048;
        run_combo(&ctx, time, Vec::new());
        assert!(ctx.memory(|m| m.area_rect(area_id)).is_some());

        // 动画跑完之后，弹出层该老老实实贴在按钮正下方、左沿对齐。
        for _ in 0..20 {
            time += 0.016;
            run_combo(&ctx, time, Vec::new());
        }
        let popup = ctx.memory(|m| m.area_rect(area_id)).expect("该有弹出层");
        assert!(
            (popup.left() - rect.left()).abs() < 1.0,
            "左沿该和按钮对齐，实际 {} vs {}",
            popup.left(),
            rect.left()
        );
        assert!(
            (popup.top() - rect.bottom()).abs() < 1.0,
            "该紧贴按钮下沿（不重叠、不留缝），实际 {} vs {}",
            popup.top(),
            rect.bottom()
        );

        // 点窗口另一头：收起。收起是动画，所以这一帧还得画。
        let away = Pos2::new(380.0, 280.0);
        time += 0.016;
        run_combo(&ctx, time, press(away));
        time += 0.016;
        run_combo(&ctx, time, release(away));
        assert!(
            ctx.memory(|m| m.area_rect(area_id)).is_some(),
            "收起动画第一帧还得画，不然会硬切"
        );

        // 动画播完（0.20 秒）之后彻底消失。
        // 注意不能用 `area_rect` 判断：egui 的 `Areas` 只增不减，收起之后
        // 那个矩形还留在记忆里。要问的是「开关状态」和「还在不在画」。
        for _ in 0..20 {
            time += 0.016;
            run_combo(&ctx, time, Vec::new());
        }
        let open = ctx
            .data(|d| d.get_temp::<bool>(area_id.with("combo-open")))
            .unwrap_or(false);
        assert!(!open, "动画播完开关该是关着的");
    }

    /// 菜单里每一项都撑满整行、字居中 —— 不然下拉框一宽，字全挤在左边。
    #[test]
    fn a_combo_row_fills_the_width_and_centers_its_text() {
        let ctx = egui::Context::default();
        let mut row = Rect::NOTHING;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(300.0, 120.0))),
                time: Some(0.0),
                ..Default::default()
            },
            |ui| {
                ui.set_width(200.0);
                row = combo_item(ui, false, "一").rect;
            },
        );
        let mut center = f32::NAN;
        for clipped in &out.shapes {
            if let egui::Shape::Text(text) = &clipped.shape {
                center = text.pos.x + text.galley.size().x * 0.5;
            }
        }
        out.textures_delta.clear();

        assert!(
            (row.width() - 200.0).abs() < 0.5,
            "整行该铺满可用宽度 200，实际 {}",
            row.width()
        );
        assert!(
            (center - row.center().x).abs() < 0.5,
            "字心该落在行中线 {} 上，实际 {}",
            row.center().x,
            center
        );
    }

    /// 点中没选的那一项才写回去；点已经选中的那一项不该把值再翻一遍。
    #[test]
    fn a_combo_row_only_writes_back_when_the_choice_changes() {
        let ctx = egui::Context::default();

        /// 跑一帧两行菜单，返回（「二」那一行，选中值，有没有报 changed）。
        fn frame(
            ctx: &egui::Context,
            picked: i32,
            time: f64,
            events: Vec<egui::Event>,
        ) -> (Rect, i32, bool) {
            let mut row = Rect::NOTHING;
            let mut now = picked;
            let mut changed = false;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(200.0, 120.0))),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    ui.set_width(160.0);
                    combo_value(ui, &mut now, 1, "一");
                    let resp = combo_value(ui, &mut now, 2, "二");
                    row = resp.rect;
                    changed = resp.changed();
                },
            );
            out.textures_delta.clear();
            (row, now, changed)
        }

        // 第一帧只是把位置量出来（点要等鼠标动过才认）。
        let (row, picked, _) = frame(&ctx, 1, 0.0, Vec::new());
        assert_eq!(picked, 1);

        let at = row.center();
        let click = |pressed: bool| {
            vec![
                egui::Event::PointerMoved(at),
                egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };

        frame(&ctx, 1, 0.016, click(true));
        let (_, picked, changed) = frame(&ctx, 1, 0.032, click(false));
        assert!(changed, "点中「二」该报 changed");
        assert_eq!(picked, 2, "选中的值该换成 2");

        // 再点一次同一项：值没变，就不该再报一次 changed。
        frame(&ctx, 2, 0.048, click(true));
        let (_, picked, changed) = frame(&ctx, 2, 0.064, click(false));
        assert!(!changed, "选中的还是它，不该再报 changed");
        assert_eq!(picked, 2);
    }

    /// 按钮上的字默认顶格，居中的那颗字心落在整颗胶囊的中线上
    /// （菜单项文字也是整行居中，两者共用同一条中心线）。
    #[test]
    fn a_centered_combo_puts_its_label_on_the_middle() {
        /// 跑一帧，返回（字心，胶囊中线）。
        ///
        /// 居中模式对的是**整颗胶囊**的中线，不再扣掉右侧箭头那一段：
        /// 扣掉的话字心会比菜单项字心偏左半个箭头宽。
        fn probe(centered: bool) -> (f32, f32) {
            let ctx = egui::Context::default();
            crate::install_fonts(&ctx);
            install(&ctx, aicraft_core::settings::ThemeColor::default());
            let mut rect = Rect::NOTHING;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 120.0))),
                    time: Some(0.0),
                    ..Default::default()
                },
                |ui| {
                    let mut picked = 0;
                    let resp = if centered {
                        combo_centered(ui, "center-test", "全部版本", 160.0, |ui| {
                            combo_value(ui, &mut picked, 1, "一");
                        })
                    } else {
                        combo(ui, "center-test", "全部版本", 160.0, |ui| {
                            combo_value(ui, &mut picked, 1, "一");
                        })
                    };
                    rect = resp.rect;
                },
            );
            let mut center = f32::NAN;
            for clipped in &out.shapes {
                if let egui::Shape::Text(text) = &clipped.shape {
                    center = text.pos.x + text.galley.size().x * 0.5;
                }
            }
            out.textures_delta.clear();
            (center, rect.center().x)
        }

        let (center, middle) = probe(true);
        assert!(
            (center - middle).abs() < 1.0,
            "居中的字该落在胶囊中线 {} 上，实际 {}",
            middle,
            center
        );

        let (center, middle) = probe(false);
        assert!(
            center < middle - 10.0,
            "不居中的那颗还是顶格：字心 {} 不该靠近中线 {}",
            center,
            middle
        );
    }

    /// 拉出来这段：起手整块藏在按钮后面，收尾正好就位，中途不甩太远。
    #[test]
    fn the_pull_starts_hidden_behind_the_button_and_lands_on_the_spot() {
        // 下拉框：往下长，按钮下沿是 100。
        let down = Pull::new(100.0, true);
        let height = 180.0;

        // 起手要藏得够深：浮层顶端被推到按钮下沿之上（含余量），整块才真的在线里侧。
        let start = down.offset(0.0, height);
        assert!(
            start.y <= -(height + PULL_MARGIN),
            "起手该整块缩在按钮后面，实际位移 {}",
            start.y
        );

        // 收尾不偏不倚。
        assert_eq!(down.offset(1.0, height), Vec2::ZERO, "就位之后不偏不倚");

        // 往上弹的菜单是反方向。
        let up = Pull::new(100.0, false);
        assert!(up.offset(0.0, height).y >= height + PULL_MARGIN);
        assert_eq!(up.offset(1.0, height), Vec2::ZERO);

        // 走完一遍真实的时间线：单调往里收，一帧都不许往外退。
        let mut last = f32::NEG_INFINITY;
        for i in 0..=100 {
            let eased = egui::emath::easing::quadratic_in_out(i as f32 / 100.0);
            let y = down.offset(eased, height).y;
            assert!(y >= last, "滑动该是单调的，第 {} 步退回去了", i);
            last = y;
        }

        // 头几帧得真的「还没怎么动」：一开就窜出去一大截，看着就是硬切。
        let early = down.offset(egui::emath::easing::quadratic_in_out(0.1), height).y;
        assert!(
            early < -height * 0.85,
            "头一成时间该只挪了一点点（还基本藏着），实际已经到 {}",
            early
        );
    }

    /// 裁剪线钉在按钮那条边上：藏在里侧的那截被切掉，外侧的留着。
    #[test]
    fn the_pull_clips_everything_still_behind_the_button() {
        // 下拉框：按钮下沿在 100，浮层从那儿往下长。
        let below = Rect::from_min_max(Pos2::new(20.0, 100.0), Pos2::new(140.0, 300.0));
        let clip = Pull::new(100.0, true).clip(below);
        assert_eq!(clip.top(), 100.0, "按钮下沿以上该切掉");
        assert_eq!(clip.bottom(), below.bottom());

        // 往上弹的菜单：按钮上沿在 300，浮层从那儿往上长。
        let above = Rect::from_min_max(Pos2::new(20.0, 100.0), Pos2::new(140.0, 300.0));
        let clip = Pull::new(300.0, false).clip(above);
        assert_eq!(clip.bottom(), 300.0, "按钮上沿以下该切掉");
        assert_eq!(clip.top(), above.top());

        // 浮层被窗口挤到按钮另一边时，那条线退回浮层自己的边，不能把它切没了。
        let pushed = Rect::from_min_max(Pos2::new(20.0, 40.0), Pos2::new(140.0, 96.0));
        let clip = Pull::new(100.0, true).clip(pushed);
        assert!(clip.is_positive(), "被挤开之后不该整块被切掉");
        assert_eq!(clip.top(), pushed.top());
    }

    /// 拉出来的那几帧：浮层被按钮那条线切着，只露出线外侧的部分。
    ///
    /// 光验 `Pull` 自己不够 —— 真正决定观感的是「图形挪了、裁剪线没挪」这件事，
    /// 得看画出来的那一堆形状。
    #[test]
    fn the_pulled_layer_slides_out_from_behind_the_button() {
        let ctx = egui::Context::default();
        let area_id = Id::unique("pull-frame-area");
        let anim_id = Id::unique("pull-frame-anim");
        let color = Color32::from_rgb(0x12, 0x34, 0x56);

        /// 跑一帧，返回这一帧里那块已知颜色的矩形。
        fn panel(ctx: &egui::Context, area: Id, anim: Id, open: bool, time: f64, color: Color32) -> (Rect, Rect) {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 300.0))),
                    time: Some(time),
                    ..Default::default()
                },
                |ui| {
                    // 和下拉框一样：浮层紧贴按钮下沿（120），不留缝。
                    let layer = SpringLayer::new(area, anim, open, Pos2::new(20.0, 120.0))
                        .pivot(Align2::LEFT_TOP)
                        .width(160.0)
                        .pull_from(120.0, true);
                    spring_layer(ui.ctx(), layer, |ui| {
                        let (rect, _) =
                            ui.allocate_exact_size(Vec2::new(160.0, 120.0), Sense::hover());
                        ui.painter().rect_filled(rect, 0.0, color);
                    });
                },
            );
            out.textures_delta.clear();
            let mut painted = Rect::NOTHING;
            let mut clip = Rect::NOTHING;

            for shape in &out.shapes {
                if let Shape::Rect(r) = &shape.shape
                    && r.fill == color
                {
                    painted = r.rect;
                    clip = shape.clip_rect;
                }
            }
            (painted, clip)
        }

        // 先关一帧，把动画登记成 0。
        let mut time = 0.0_f64;
        panel(&ctx, area_id, anim_id, false, time, color);

        // 开起来。Area 第一帧要先量一遍尺寸（那一帧什么都不画），所以往下多走几步，
        // 找到第一个真画出来的帧。
        let mut first: Option<(Rect, Rect)> = None;
        for _ in 0..5 {
            time += 0.016;
            let (painted, clip) = panel(&ctx, area_id, anim_id, true, time, color);
            if painted.is_positive() {
                first = Some((painted, clip));
                break;
            }
        }
        let (painted, clip) = first.expect("开起来之后总得画出来");
        assert!(
            clip.top() >= 120.0 - 0.5,
            "按钮下沿以上该被切掉，实际裁剪线 {}",
            clip.top()
        );
        assert!(
            painted.top() < 120.0,
            "起手该还压在按钮后面，实际顶边 {}",
            painted.top()
        );

        // 一格一格往前推，中途总得有一帧是「露了一半、另一半还压在按钮里」。
        // （不能一步跳过去：egui 每帧最多推进一个 stable_dt。）
        let mut half_out = 0;
        for _ in 0..20 {
            time += 0.016;
            let (painted, clip) = panel(&ctx, area_id, anim_id, true, time, color);
            let at_rest = (painted.top() - 120.0).abs() < 1.0;
            if !at_rest {
                assert!(
                    clip.top() >= 120.0 - 0.5,
                    "拉的过程中裁剪线得钉在按钮下沿，实际 {}",
                    clip.top()
                );
            }
            if painted.top() < 120.0 && painted.bottom() > 120.0 {
                half_out += 1;
            }
        }
        assert!(half_out > 0, "拉出来的过程里该有几帧是半遮着的，一帧都没有说明是硬切");

        // 跑完：老老实实紧贴按钮下沿，不再被切。
        for _ in 0..40 {
            time += 0.016;
            panel(&ctx, area_id, anim_id, true, time, color);
        }
        let (painted, _) = panel(&ctx, area_id, anim_id, true, time, color);
        assert!(
            (painted.top() - 120.0).abs() < 1.0,
            "就位后该紧贴按钮下沿，实际顶边 {}",
            painted.top()
        );
        assert!(
            (painted.height() - 120.0).abs() < 1.0,
            "高度不该被裁掉，实际 {}",
            painted.height()
        );
    }

    /// 拉出来的时候，每块图形自己的裁剪框也得跟着一起挪。
    ///
    /// 下拉框的内容装在滚动区里，滚动区给列表项设的裁剪框比浮层小一圈。要是只挪
    /// 图形、不挪这层裁剪框，被滚出列表的那一截字就会被挪回可见区、露在白底外面，
    /// 而底板因为裁剪框和浮层一致反而被切光 —— 看起来就是「只有字、没有框」。
    #[test]
    fn a_clip_of_its_own_rides_along_with_the_shape() {
        let ctx = egui::Context::default();
        let area_id = Id::unique("pull-clip-area");
        let anim_id = Id::unique("pull-clip-anim");
        let color = Color32::from_rgb(0x12, 0x34, 0x56);

        /// 跑一帧，返回那块已知颜色的矩形和它自己的裁剪框。
        fn panel(
            ctx: &egui::Context,
            area: Id,
            anim: Id,
            open: bool,
            time: f64,
            color: Color32,
        ) -> Option<(Rect, Rect)> {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 300.0))),
                    time: Some(time),
                    ..Default::default()
                },
                |ui| {
                    let layer = SpringLayer::new(area, anim, open, Pos2::new(20.0, 120.0))
                        .pivot(Align2::LEFT_TOP)
                        .width(160.0)
                        .pull_from(120.0, true);
                    spring_layer(ui.ctx(), layer, |ui| {
                        // 和滚动区一样：给这一块单独收一圈裁剪框，比浮层小。
                        let mut child = ui.new_child(
                            egui::UiBuilder::new()
                                .max_rect(Rect::from_min_size(Pos2::new(20.0, 120.0), Vec2::new(160.0, 120.0))),
                        );
                        let narrow = Rect::from_min_size(Pos2::new(20.0, 140.0), Vec2::new(160.0, 80.0));
                        child.set_clip_rect(narrow);
                        child.painter().rect_filled(narrow, 0.0, color);
                    });
                },
            );
            out.textures_delta.clear();
            for shape in &out.shapes {
                if let Shape::Rect(r) = &shape.shape
                    && r.fill == color
                    && r.rect.is_positive()
                {
                    return Some((r.rect, shape.clip_rect));
                }
            }
            None
        }

        let mut time = 0.0_f64;
        panel(&ctx, area_id, anim_id, false, time, color);

        // 收两帧中间态：偏移不同，但「图形和它自己裁剪框的相对位置」该一直不变。
        let mut seen: Vec<(Rect, Rect)> = Vec::new();
        for _ in 0..24 {
            time += 0.016;
            if let Some((painted, clip)) = panel(&ctx, area_id, anim_id, true, time, color) {
                seen.push((painted, clip));
            }
        }
        assert!(seen.len() >= 3, "动画期间该拍到几帧，实际 {}", seen.len());

        let first = seen[0];
        for (painted, clip) in &seen {
            assert!(
                ((painted.top() - clip.top()) - (first.0.top() - first.1.top())).abs() < 0.5,
                "裁剪框没跟着图形一起挪：矩形 {:?} 的裁剪框 {:?}，第一帧是 {:?} / {:?}",
                painted,
                clip,
                first.0,
                first.1
            );
        }

        // 而且要真的挪过：抓到的那几帧里至少有一帧还没站定（站定在 140），
        // 不然上面那圈断言全是空转。
        assert!(
            seen.iter().any(|(painted, _)| painted.top() < 140.0 - 0.5),
            "动画该把图形挪过一段，实际一路都在 140 没动",
        );
    }

    /// 缩放淡入的变换：起手缩到 94%、归位时严丝合缝。
    #[test]
    fn the_spring_transform_starts_small_and_settles_exactly() {
        let origin = Pos2::new(200.0, 260.0);

        let start = spring_transform(0.0, origin, 5.0);
        assert!(
            (start.scaling - 0.94).abs() < 1e-4,
            "起手该缩到 94%，实际 {}",
            start.scaling
        );
        // 往 origin 那边偏，再加上 drift 那一下。
        assert!(start.translation.length() > 1.0, "起手该离 origin 有一点距离");
        assert!(
            start.translation.y > start.translation.x,
            "drift 是竖直方向的那一份，该压过横向的偏移"
        );

        let end = spring_transform(1.0, origin, 5.0);
        assert!((end.scaling - 1.0).abs() < 1e-4, "归位时该是原大小");
        assert!(
            end.translation.length() < 1e-4,
            "归位时不该还偏着，实际 {:?}",
            end.translation
        );
    }

    /// 不裁剪的那条路（首页版本菜单）：动画期间整块始终完整，四角都在。
    ///
    /// 之前首页用裁剪式 pull，浮层底边被那条裁剪线整条切平，圆角就没了 —— 因为
    /// 按钮只有四十来像素宽，切出来的直边没人挡。这里钉住「每一帧的裁剪框都盖得住
    /// 整块浮层、四个角都还是圆的」这件事。
    #[test]
    fn a_drifting_layer_is_never_sliced_and_keeps_all_four_corners() {
        const RADIUS: u8 = 10;
        let ctx = egui::Context::default();
        let area_id = Id::unique("drift-frame-area");
        let anim_id = Id::unique("drift-frame-anim");
        let color = Color32::from_rgb(0x12, 0x34, 0x56);

        /// 跑一帧，返回这一帧里那块浮层的（矩形，裁剪框，圆角）。
        fn panel(
            ctx: &egui::Context,
            area: Id,
            anim: Id,
            open: bool,
            time: f64,
            color: Color32,
        ) -> Option<(Rect, Rect, CornerRadius)> {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 300.0))),
                    time: Some(time),
                    ..Default::default()
                },
                |ui| {
                    // 和首页一样：从按钮上沿往上长，不裁剪，缩放 + 淡入。
                    let layer = SpringLayer::new(area, anim, open, Pos2::new(200.0, 260.0))
                        .pivot(Align2::RIGHT_BOTTOM)
                        .width(160.0)
                        .drift(5.0);
                    spring_layer(ui.ctx(), layer, |ui| {
                        let (rect, _) =
                            ui.allocate_exact_size(Vec2::new(160.0, 120.0), Sense::hover());
                        ui.painter()
                            .rect_filled(rect, CornerRadius::same(RADIUS), color);
                    });
                },
            );
            out.textures_delta.clear();

            for shape in &out.shapes {
                if let Shape::Rect(r) = &shape.shape
                    && r.fill == color
                {
                    return Some((r.rect, shape.clip_rect, r.corner_radius));
                }
            }
            None
        }

        // 先关一帧，把动画登记成 0。
        let mut time = 0.0_f64;
        panel(&ctx, area_id, anim_id, false, time, color);

        // 一帧一帧往前推，把动画跑完。Area 头一帧只量尺寸、什么都不画，那种帧跳过。
        let mut frames = 0;
        // 还没就位的帧（缩放 ≠ 1）。有一帧就说明缩放真挂上去了。
        // 注意 back_out 是过冲曲线，这些帧的高度会略大于 120，不一定更小。
        let mut animated = 0;
        // 步子迈小一点：Area 头两帧只量尺寸不画，等真画出来的那一帧动画已经走了一段，
        // 用 16ms 一步会直接跳过缩得最小的那几帧。
        for _ in 0..120 {
            time += 0.004;
            let Some((rect, clip, corner)) = panel(&ctx, area_id, anim_id, true, time, color)
            else {
                continue;
            };
            frames += 1;
            if (rect.height() - 120.0).abs() > 0.5 {
                animated += 1;
            }

            // 四角都还在，而且是同一个半径 —— 有任何一角变成 0 就是被削平了。
            assert!(
                corner.nw > 0 && corner.nw == corner.ne && corner.nw == corner.sw && corner.nw == corner.se,
                "第 {frames} 帧四角不齐平：{corner:?}"
            );
            // 裁剪框必须盖得住整块浮层，盖不住就是被切了。
            assert!(
                clip.min.x <= rect.min.x + 0.01
                    && clip.min.y <= rect.min.y + 0.01
                    && clip.max.x >= rect.max.x - 0.01
                    && clip.max.y >= rect.max.y - 0.01,
                "第 {frames} 帧浮层被裁了：{rect:?} 对 {clip:?}"
            );
            // 等比缩放：宽高比不该变。
            let ratio = rect.width() / rect.height();
            assert!(
                (ratio - 160.0 / 120.0).abs() < 0.02,
                "第 {frames} 帧宽高比 {} 变了，说明被切过",
                ratio
            );
        }
        assert!(frames > 5, "动画该跑好几帧，实际只有 {frames} 帧");

        assert!(animated > 0, "一帧都没缩放动画的痕迹，说明变换根本没生效");

        // 跑完：老老实实占满 160×120、四角 10。
        for _ in 0..40 {
            time += 0.016;
            panel(&ctx, area_id, anim_id, true, time, color);
        }
        let (rest, _, rest_corner) =
            panel(&ctx, area_id, anim_id, true, time, color).expect("就位之后还得画着");
        assert_eq!(rest_corner, CornerRadius::same(RADIUS));
        assert!(
            (rest.width() - 160.0).abs() < 1.0,
            "就位后该占满宽度，实际 {}",
            rest.width()
        );
        assert!(
            (rest.height() - 120.0).abs() < 1.0,
            "就位后该占满高度，实际 {}",
            rest.height()
        );
    }

    /// 收起动画播完之后就不该再画了，否则那一层会一直挂在窗口上。
    #[test]
    fn a_closed_spring_layer_stops_drawing_once_the_animation_ends() {
        let ctx = egui::Context::default();
        let area_id = Id::unique("spring-test-area");
        let anim_id = Id::unique("spring-test-anim");

        let mut drawn = 0;
        let mut time = 0.0_f64;
        for _ in 0..30 {
            time += 0.016;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 300.0))),
                    time: Some(time),
                    ..Default::default()
                },
                |ui| {
                    let layer = SpringLayer::new(area_id, anim_id, false, Pos2::new(10.0, 10.0));
                    if spring_layer(ui.ctx(), layer, |ui| {
                        ui.label("浮层");
                    })
                    .is_some()
                    {
                        drawn += 1;
                    }
                },
            );
            out.textures_delta.clear();
        }
        assert_eq!(drawn, 0, "本来就没开过，一帧都不该画");
    }

    /// 版本行末尾那两枚图标键：点图标只算图标，点行别处才选中整行。
    ///
    /// 这两件事靠的是**注册顺序** —— 距离相等时 egui 取最后登记的那个。
    /// 所以这条用例真正钉住的是「图标画在行之后」：谁先画谁就被盖住。
    #[test]
    fn a_row_icon_swallows_the_click_before_the_row_does() {
        /// 一帧跑下来：三处点击各自有没有认，外加三个矩形。
        fn frame(ctx: &egui::Context, time: f64, events: Vec<egui::Event>) -> ((bool, bool, bool), (Rect, Rect, Rect)) {
            let mut hits = (false, false, false);
            let mut rects = (Rect::NOTHING, Rect::NOTHING, Rect::NOTHING);
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(420.0, 120.0))),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let row = version_item(ui, "1.20.1", None, false, ROW_ICONS_RESERVE);
                    let side = ROW_ICON_SIDE;
                    let center_y = row.rect.center().y;
                    let delete = Rect::from_center_size(
                        Pos2::new(row.rect.right() - 14.0 - side * 0.5, center_y),
                        Vec2::splat(side),
                    );
                    let manage = Rect::from_center_size(
                        Pos2::new(delete.left() - ROW_ICON_GAP - side * 0.5, center_y),
                        Vec2::splat(side),
                    );
                    let manage_resp = row_icon_button(
                        ui,
                        manage,
                        ("manage-version", 0),
                        NavGlyph::Settings,
                        true,
                        false,
                    );
                    let delete_resp = row_icon_button(
                        ui,
                        delete,
                        ("delete-version", 0),
                        NavGlyph::Trash,
                        true,
                        true,
                    );
                    hits = (row.clicked(), manage_resp.clicked(), delete_resp.clicked());
                    rects = (row.rect, manage, delete);
                },
            );
            out.textures_delta.clear();
            (hits, rects)
        }

        /// 在 `at` 上按下再抬起，返回这一下被谁认下了。
        ///
        /// 每次点击都要一只新的 `Context`：egui 的输入历史不许时间倒退，
        /// 同一只 ctx 上从头再跑一遍会当场 panic。
        fn click_at(at: Pos2) -> (bool, bool, bool) {
            let ctx = egui::Context::default();
            frame(&ctx, 0.0, Vec::new());
            let mut hits = (false, false, false);
            for (n, pressed) in [true, false].into_iter().enumerate() {
                let events = vec![
                    egui::Event::PointerMoved(at),
                    egui::Event::PointerButton {
                        pos: at,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ];
                let (this, _) = frame(&ctx, 0.016 * (n as f64 + 1.0), events);
                hits = (hits.0 || this.0, hits.1 || this.1, hits.2 || this.2);
            }
            hits
        }

        let ctx = egui::Context::default();
        let (_, (row, manage, delete)) = frame(&ctx, 0.0, Vec::new());
        assert!(row.width() > 200.0);
        // 齿轮：只有管理响，整行不该跟着被选中。
        let hits = click_at(manage.center());
        assert_eq!(hits, (false, true, false), "点齿轮只该进管理页");
        // 垃圾桶：同理，而且不能顺手把整行也选上。
        let hits = click_at(delete.center());
        assert_eq!(hits, (false, false, true), "点垃圾桶只该走删除");
        // 行本身（离图标足够远的地方）：照旧整行可点。
        let hits = click_at(Pos2::new(row.left() + 60.0, row.center().y));
        assert_eq!(hits, (true, false, false), "行的别处仍然选中整行");
    }
    /// 首页那颗齿轮：点得着；没有版本可选时点不着。
    ///
    /// 它自己只负责「有没有被点」这一件事，跳转到管理页是调用方的事，
    /// 所以这里只验手感：可点时认得出点击、禁用时彻底收不到。
    #[test]
    fn the_gear_reacts_to_clicks_only_when_it_is_enabled() {
        /// 空跑一帧拿到齿轮的矩形：点击要落在它身上，而位置得先问一次才知道。
        fn gear_rect(ctx: &egui::Context, enabled: bool) -> Rect {
            let mut rect = Rect::NOTHING;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(200.0, 100.0))),
                    time: Some(0.0),
                    ..Default::default()
                },
                |ui| rect = gear_button_sized(ui, enabled, 34.0).rect,
            );
            out.textures_delta.clear();
            rect
        }

        /// 在 `at` 上按下再抬起，返回这两帧里齿轮有没有被认成点击。
        fn clicked_at(ctx: &egui::Context, at: Pos2, enabled: bool, start: f64) -> bool {
            let mut clicked = false;
            let mut time = start;
            for pressed in [true, false] {
                time += 0.016;
                let events = vec![
                    egui::Event::PointerMoved(at),
                    egui::Event::PointerButton {
                        pos: at,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ];
                let mut out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(200.0, 100.0))),
                        time: Some(time),
                        events,
                        ..Default::default()
                    },
                    |ui| clicked |= gear_button_sized(ui, enabled, 34.0).clicked(),
                );
                out.textures_delta.clear();
            }
            clicked
        }

        let ctx = egui::Context::default();
        let center = gear_rect(&ctx, true).center();
        assert!(
            clicked_at(&ctx, center, true, 0.032),
            "可点的齿轮该认得出这一下"
        );

        // 禁用：同样的两帧下去，一声都不该响。
        let ctx = egui::Context::default();
        let center = gear_rect(&ctx, false).center();
        assert!(
            !clicked_at(&ctx, center, false, 0.032),
            "没选版本时齿轮是灰的，点了也不该有反应"
        );
    }

    /// 管理页那一栏的字围着中轴排：给同一个字框，居中的应当正好落在正中。
    ///
    /// 账户页那栏不走居中（顶上还有一行头像），所以两种对齐都得留着 ——
    /// 这条用例同时把「另一种确实没被顺手改掉」钉住。
    #[test]
    fn a_centered_nav_row_puts_its_text_on_the_middle() {
        /// 跑一帧，返回（文字横向中心，这一行的横向中心）。
        fn probe(centered: bool) -> (f32, f32) {
            let ctx = egui::Context::default();
            let mut row = Rect::NOTHING;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(200.0, 60.0))),
                    time: Some(0.0),
                    ..Default::default()
                },
                |ui| {
                    ui.set_width(160.0);
                    row = nav_item(ui, "模组 0", false, centered).rect;
                },
            );
            let mut center = f32::NAN;
            for clipped in &out.shapes {
                if let egui::Shape::Text(text) = &clipped.shape {
                    center = text.pos.x + text.galley.size().x * 0.5;
                }
            }
            out.textures_delta.clear();
            (center, row.center().x)
        }

        let (center, row_center) = probe(true);
        assert!(
            (center - row_center).abs() < 0.5,
            "居中的字该落在行中线 {} 上，实际 {}",
            row_center,
            center
        );

        let (center, row_center) = probe(false);
        assert!(
            center < row_center - 10.0,
            "不居中的那栏还是顶格：字心 {} 不该靠近行中线 {}",
            center,
            row_center
        );
    }

    /// 返回按钮：指针压上去要换底、点一下要认得出，悬停提示挂在调用方。
    #[test]
    fn the_back_button_lights_up_under_the_pointer_and_answers_a_click() {
        // 这条要量「过渡走到一半」的样子，得先确保动画是开着的 ——
        // 同进程里别的用例会把那个全局开关拨来拨去，串起来跑。
        let _guard = SWITCH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_animations(true);

        /// 跑一帧，返回（按钮矩形，底色，认没认成点击）。
        fn frame(
            ctx: &egui::Context,
            at: Option<Pos2>,
            pressed: Option<bool>,
            time: f64,
        ) -> (Rect, Option<Color32>, bool) {
            let mut events = Vec::new();
            if let Some(pos) = at {
                events.push(egui::Event::PointerMoved(pos));
            }
            if let (Some(pos), Some(pressed)) = (at, pressed) {
                events.push(egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let mut rect = Rect::NOTHING;
            let mut clicked = false;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(120.0, 60.0))),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let resp = back_button(ui);
                    rect = resp.rect;
                    clicked = resp.clicked();
                },
            );
            // 圆角框是这一层里唯一的矩形，底色从它身上取。
            let mut fill = None;
            for clipped in &out.shapes {
                if let egui::Shape::Rect(r) = &clipped.shape {
                    fill = Some(r.fill);
                }
            }
            out.textures_delta.clear();
            (rect, fill, clicked)
        }

        let ctx = egui::Context::default();
        let (rect, idle, _) = frame(&ctx, None, None, 0.0);
        assert_eq!(idle, Some(card_fill()), "没指针时是白底");

        // 指针压上来之后要「淡」过去：0.12 秒的过渡里，前一帧该停在半路，
        // 走到头才是满的淡绿底。一帧就到位说明过渡压根没接上。
        let center = rect.center();
        let (_, early, _) = frame(&ctx, Some(center), None, 0.016);
        assert_ne!(early, Some(card_fill()), "指针上来第一帧就该动起来");
        assert_ne!(early, Some(accent_soft()), "可 0.12 秒还没走完，不该一帧到位");
        let mut t = 0.016;
        let mut settled = early;
        for _ in 0..12 {
            t += 0.016;
            settled = frame(&ctx, Some(center), None, t).1;
        }
        assert_eq!(settled, Some(accent_soft()), "过渡走完该是满的淡绿底");

        // 按下、抬起两帧：第二帧才认得出这一下。
        frame(&ctx, Some(center), Some(true), t + 0.016);
        let (_, _, clicked) = frame(&ctx, Some(center), Some(false), t + 0.032);
        assert!(clicked, "点下去该返回上一页");
    }

    /// 悬停过渡的两块地基：进度在两头取整，颜色在两支实色之间插值。
    ///
    /// 这条盯两个最容易写坏的地方：一是关掉动画之后必须当帧到位
    /// （不是把时长缩成 0 却还问动画管理器要值），二是插值不能借道 alpha ——
    /// 卡片底色本来就半透明，叠一层半透明的上去会把底下的壁纸一起带偏。
    #[test]
    fn the_hover_fade_runs_from_one_colour_to_the_other() {
        // 两头必须正好是原来那两支颜色，不能差一档。
        assert_eq!(hover_fill(CARD, CARD_HOVER, 0.0), CARD);
        assert_eq!(hover_fill(CARD, CARD_HOVER, 1.0), CARD_HOVER);

        // 半路上落在两者之间：比白底深、比悬停色浅，而且是不透明的。
        let half = hover_fill(CARD, CARD_HOVER, 0.5);
        assert_eq!(half.a(), 255, "两支实色之间插值不该动透明度");
        let [r, _, _, _] = half.to_srgba_unmultiplied();
        assert!(r < 0xFF && r > 0xF3, "半路该落在白与浅灰之间，实际红通道 {r}");

        // 从全透明起步时只推透明度：中间那几帧不能先发灰再亮起来。
        // `Color32` 是预乘存的，半透明绕回来会差一档，所以按 ±1 比。
        let rising = hover_fill(Color32::TRANSPARENT, CARD_HOVER, 0.5);
        let [r, g, b, a] = rising.to_srgba_unmultiplied();
        let [tr, tg, tb, _] = CARD_HOVER.to_srgba_unmultiplied();
        for (got, want, ch) in [(r, tr, "红"), (g, tg, "绿"), (b, tb, "蓝")] {
            assert!(
                (got as i32 - want as i32).abs() <= 1,
                "淡入途中{ch}通道该一直是目标色 {want}，实际 {got}"
            );
        }
        assert!(a > 0 && a < 255, "半路透明度该在中间，实际 {a}");

        // 动画关着时进度当帧给到位，不留在半路上。
        let _guard = SWITCH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let ctx = egui::Context::default();
        set_animations(false);
        let id = egui::Id::unique(egui::IdSalt::new("hover-test"));
        assert_eq!(hover_t(&ctx, id, true), 1.0);
        assert_eq!(hover_t(&ctx, id, false), 0.0);
        set_animations(true);
    }

    /// 确认框的底板与两颗键都得真画出来，而且什么都没按时不该有答案。
    ///
    /// 这条用例防的是「弹窗还在、按钮没了」这类只在真窗口里才看得出的坏法：
    /// 两颗键包在 `horizontal` 里，布局一改就可能整排被挤没，
    /// 而点空只是没反应，肉眼根本看不出坏了。
    #[test]
    fn the_confirm_dialog_paints_its_buttons_and_stays_pending_until_pressed() {
        let ctx = egui::Context::default();
        let mut answer = Answer::Confirmed;
        let mut buttons = 0;

        // 头一帧只量尺寸、什么都不画，得多跑几帧才看得到按钮。
        for step in 0..4 {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(500.0, 400.0))),
                    time: Some(step as f64 * 0.016),
                    ..Default::default()
                },
                |ui| {
                    answer = confirm_dialog(
                        ui.ctx(),
                        false,
                        Confirm {
                            id: "aicraft-test-confirm",
                            title: "删除此版本？",
                            subject: Some("26.3"),
                            lines: &["删了就没了。"],
                            danger: true,
                            warn: true,
                            confirm: "确认删除",
                            width: 380.0,
                        },
                    );
                },
            );
            out.textures_delta.clear();

            // 两颗键都是 DIALOG_BUTTON_HEIGHT 高；取最后一帧数。
            buttons = 0;
            for shape in &out.shapes {
                if let Shape::Rect(r) = &shape.shape
                    && (r.rect.height() - DIALOG_BUTTON_HEIGHT).abs() < 0.5
                {
                    buttons += 1;
                }
            }
        }

        assert_eq!(answer, Answer::Pending, "一帧都没点，不该有答案");
        assert_eq!(buttons, 2, "取消与确认两颗键都得画出来，实际 {buttons} 颗");
    }

    /// 两条开关用例都会改全局的「有没有动画」，串起来跑，免得互相踩。
    static SWITCH_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// 无头跑一帧开关，返回圆点的横坐标。
    ///
    /// 圆点是这一帧最后一个 `Shape::Circle`（沟槽是 `Rect`，文字是 `Text`），
    /// 位置就是它的 `center.x`。没画出来就返回 `NaN`，让断言自己炸。
    fn run_switch_frame(ctx: &egui::Context, on: bool, step: u32) -> f32 {
        let mut knob_x = f32::NAN;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(320.0, 60.0))),
                time: Some(step as f64 * 0.016),
                ..Default::default()
            },
            |ui| {
                switch(ui, "测试开关", on, true);
            },
        );
        // 不落地贴图，否则 egui 会在 drop 时抱怨有未应用的 delta。
        out.textures_delta.clear();
        for shape in &out.shapes {
            if let Shape::Circle(circle) = &shape.shape {
                knob_x = circle.center.x;
            }
        }
        knob_x
    }

    /// 弹性曲线的形状：两头正好落在 0 和 1，中途明显冲过 1，然后一路收回。
    ///
    /// 这条只管纯函数，跑得快；真画出来的那份见
    /// [`the_switch_knob_overshoots_then_settles`]。
    #[test]
    fn the_switch_bounce_overshoots_then_settles() {
        assert_eq!(switch_bounce(0.0), 0.0, "起点必须精确落在关位");
        assert_eq!(switch_bounce(1.0), 1.0, "终点必须精确落在开位");

        let samples: Vec<f32> = (0..=200).map(|i| switch_bounce(i as f32 / 200.0)).collect();
        let peak = samples.iter().cloned().fold(f32::MIN, f32::max);
        assert!(
            peak > 1.10,
            "要看得见「弹」，峰值至少得过 1.10，实际 {peak:.4}"
        );
        // 圆点只有 15px 的行程，过冲再大就从胶囊里探出去了。
        assert!(
            peak < 1.20,
            "峰值压 1.20 以下，否则圆点会撞出沟槽，实际 {peak:.4}"
        );

        // 过了最高点就该一路收回，不能在末端抖。
        let peak_at = samples.iter().position(|v| *v == peak).expect("总有峰值");
        for pair in samples[peak_at..].windows(2) {
            assert!(
                pair[1] <= pair[0] + 1e-6,
                "过了峰值该单调收尾，{} -> {} 又抬了头",
                pair[0],
                pair[1]
            );
        }
    }

    /// 真画一帧：关变开时圆点得先冲过终点、再退回来落位。
    ///
    /// 这条防两种坏法：一是动画压根没接上（一帧就跳到位），二是过冲失控
    /// （圆点顶出胶囊）。两者在真窗口里都是一闪而过，只能靠逐帧量坐标抓。
    #[test]
    fn the_switch_knob_overshoots_then_settles() {
        let _guard = SWITCH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_animations(true);

        let ctx = egui::Context::default();
        // 先关着跑几帧，把动画的起点稳下来。
        let mut start = f32::NAN;
        for step in 0..3 {
            start = run_switch_frame(&ctx, false, step);
        }
        assert!(start.is_finite(), "关位也该画出圆点来");

        // 再打开，逐帧记下圆点走到哪。0.30 秒的动画，27 帧足够跑完。
        let mut xs = Vec::new();
        for step in 3..30 {
            xs.push(run_switch_frame(&ctx, true, step));
        }
        assert!(xs.iter().all(|x| x.is_finite()), "每一帧都得有圆点");

        let end = *xs.last().expect("跑过就有值");
        let peak = xs.iter().cloned().fold(f32::MIN, f32::max);

        // 关位到开位是 15px：`TRACK_W - KNOB - 2 * KNOB_INSET`。
        assert!(
            (end - start - 15.0).abs() < 0.51,
            "收尾该正好挪 15px，实际 {:.2}px",
            end - start
        );
        assert!(
            peak - end > 0.5,
            "圆点得越过终点一点才算弹，实际只多 {:.2}px",
            peak - end
        );
        assert!(
            peak - end <= 2.01,
            "过冲最多 2px，再多就顶出沟槽了，实际 {:.2}px",
            peak - end
        );
        // 冲过终点之后就只往回退，不会再往右窜第二次 —— 那才叫弹回来。
        let peak_at = xs.iter().position(|x| *x == peak).expect("总有峰值");
        for pair in xs[peak_at..].windows(2) {
            assert!(
                pair[1] <= pair[0] + 0.01,
                "过了峰值该一路收回，{:.2} -> {:.2} 又往右窜了",
                pair[0],
                pair[1]
            );
        }
    }

    /// 「界面切换时播放过渡动画」关掉之后，开关不能还停在半路上。
    ///
    /// 关掉动画不是把时长缩到 0，而是干脆不问动画管理器要值 ——
    /// 这条用例盯的就是那个分支真的走了。
    #[test]
    fn the_switch_lands_at_once_when_animations_are_off() {
        let _guard = SWITCH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let ctx = egui::Context::default();

        set_animations(true);
        let off = run_switch_frame(&ctx, false, 0);
        assert!(off.is_finite(), "关位也该画出圆点来");

        set_animations(false);
        let on = run_switch_frame(&ctx, true, 1);
        let still = run_switch_frame(&ctx, true, 2);
        set_animations(true);

        assert!(
            (on - off - 15.0).abs() < 0.01,
            "动画关着时圆点该当帧到位，实际挪了 {:.2}px",
            on - off
        );
        assert!(
            (still - on).abs() < 0.01,
            "到位之后就别再动了，{} -> {}",
            on,
            still
        );
    }

    #[test]
    fn the_first_flip_still_knows_which_way_it_is_going() {
        let ctx = egui::Context::default();
        let mut mark = None;
        // 头一帧停在第 0 页：不该动，但要记住自己停在哪。
        assert!(step_slide(&mut mark, 0, true, &ctx).is_none());
        // 翻到第 1 页：这一步是往后的，得从左边滑进来。
        let (progress, forward) = step_slide(&mut mark, 1, true, &ctx).expect("翻页头一帧要有动画");
        assert!(progress.abs() < 0.001, "头一帧该从边上起步，实际 {progress}");
        assert!(forward, "第 0 页到第 1 页是往后翻");
    }

    #[test]
    fn going_back_slides_the_other_way() {
        let ctx = egui::Context::default();
        let mut mark = None;
        step_slide(&mut mark, 2, true, &ctx);
        let (_, forward) = step_slide(&mut mark, 1, true, &ctx).expect("往回翻也要有动画");
        assert!(!forward, "第 2 页到第 1 页是往前翻");
    }

    #[test]
    fn a_page_slides_in_from_the_side_it_should() {
        // 起步那一刻还在边上，落位之后正好在原处。
        let forward = step_enter(0.0, true);
        assert!(forward.dx < 0.0, "往后翻该从左边进来，实际 {}", forward.dx);
        assert!(forward.alpha.abs() < 0.001);

        let back = step_enter(0.0, false);
        assert!(back.dx > 0.0, "往前翻该从右边进来，实际 {}", back.dx);

        let settled = step_enter(1.0, true);
        assert!(settled.dx.abs() < 0.001, "落位后不该还有偏移");
        assert!((settled.alpha - 1.0).abs() < 0.001);
    }

    /// 无头跑一帧拆开热区的下拉框，返回两半的矩形、浮层 id、以及两半各自认没认这次点击。
    fn run_split_combo(
        ctx: &egui::Context,
        time: f64,
        events: Vec<egui::Event>,
    ) -> (Rect, Rect, Id, bool, bool) {
        let mut text_rect = Rect::NOTHING;
        let mut arrow_rect = Rect::NOTHING;
        let mut popup_id = Id::NULL;
        let mut text_clicked = false;
        let mut arrow_clicked = false;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 300.0))),
                time: Some(time),
                events,
                ..Default::default()
            },
            |ui| {
                let mut picked = 0;
                let hit = combo_split(ui, "split-combo", "全部版本", 120.0, |ui| {
                    ui.selectable_value(&mut picked, 1, "一");
                });
                text_rect = hit.text.rect;
                arrow_rect = hit.arrow.rect;
                text_clicked = hit.text.clicked();
                arrow_clicked = hit.arrow.clicked();
                popup_id = ui.make_persistent_id("split-combo").with("combo-popup");
            },
        );
        out.textures_delta.clear();
        (text_rect, arrow_rect, popup_id, text_clicked, arrow_clicked)
    }

    /// 两半得首尾相接、拼满整颗按钮：中间漏一条缝的话，那条缝点下去谁都不管。
    #[test]
    fn a_split_combo_cuts_its_button_in_two_without_a_gap() {
        let ctx = egui::Context::default();
        let (text, arrow, _, _, _) = run_split_combo(&ctx, 0.0, Vec::new());
        assert!(text.left() < arrow.left(), "字那半得在左边");
        assert!(
            (text.right() - arrow.left()).abs() < 0.01,
            "两半之间不该留缝：{} -> {}",
            text.right(),
            arrow.left()
        );
        assert!((text.top() - arrow.top()).abs() < 0.01);
        assert!((text.bottom() - arrow.bottom()).abs() < 0.01);
        // 箭头那半不能窄到点不着：至少得容得下箭头本身。
        assert!(arrow.width() >= 10.0, "箭头热区太窄：{}", arrow.width());
    }

    /// 一行里并排站着的那几样控件，中心必须落在同一条线上。
    ///
    /// 玩家报过这个：三颗图标键跟右边的开关不在一条水平线上（DEV.md 条目 120）。
    /// 图标键是 24 见方，开关的框当年是 26 高、沟槽居中在框里，两个中心
    /// 就差 (26 - 24) / 2 像素。现在两边都从 ROW_CONTROL_H 取高度，这条用例
    /// 把「错开一像素」钉死：以后谁再单独改其中一边的高度，这里会先红。
    #[test]
    fn a_row_puts_its_icons_and_its_switch_on_one_line() {
        let _guard = SWITCH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_animations(false);
        let ctx = egui::Context::default();

        let mut centres: Vec<(&'static str, f32)> = Vec::new();
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 120.0))),
                ..Default::default()
            },
            |ui| {
                ui.horizontal(|ui| {
                    let info = info_button(ui, true);
                    centres.push(("info", info.rect.center().y));
                    let folder = folder_button(ui, true);
                    centres.push(("folder", folder.rect.center().y));
                    let trash = trash_button(ui, true);
                    centres.push(("trash", trash.rect.center().y));
                    let toggle = ui
                        .allocate_ui(egui::vec2(40.0, ROW_CONTROL_H), |ui| {
                            switch(ui, "", true, true)
                        })
                        .inner;
                    centres.push(("switch", toggle.rect.center().y));
                });
            },
        );
        out.textures_delta.clear();

        let first = centres.first().expect("总得画出点什么").1;
        for (name, y) in &centres {
            assert!(
                (y - first).abs() < 0.01,
                "{name} 的中心在 {y:.2}，第一个在 {first:.2} —— 同一行里错开了"
            );
        }
    }
    /// 点字只报字被点了，菜单不许摊开；点箭头才展开。
    #[test]
    fn a_split_combo_opens_only_from_its_arrow() {
        let ctx = egui::Context::default();
        let press = |pos: Pos2| {
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };
        let release = |pos: Pos2| {
            vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }]
        };

        let (text, arrow, popup_id, _, _) = run_split_combo(&ctx, 0.0, Vec::new());
        let mut time = 0.0_f64;
        time += 0.016;
        let (_, _, _, text_clicked, arrow_clicked) = run_split_combo(&ctx, time, press(text.center()));
        time += 0.016;
        let (_, _, _, text_clicked2, _) = run_split_combo(&ctx, time, release(text.center()));
        assert!(text_clicked || text_clicked2, "点字那半该认出这次点击");
        assert!(!arrow_clicked, "点字那半不该被箭头认领");
        assert!(
            ctx.memory(|m| m.area_rect(popup_id)).is_none(),
            "点字是「改字」，不该摊开菜单"
        );

        // 再点箭头：这回菜单该出来了。
        for _ in 0..4 {
            time += 0.016;
            run_split_combo(&ctx, time, Vec::new());
        }
        time += 0.016;
        run_split_combo(&ctx, time, press(arrow.center()));
        time += 0.016;
        run_split_combo(&ctx, time, release(arrow.center()));
        assert!(
            ctx.memory(|m| m.area_rect(popup_id)).is_some(),
            "点箭头该把菜单摊开"
        );
    }

    fn pill_press(pos: Pos2) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ]
    }

    fn pill_release(pos: Pos2) -> Vec<egui::Event> {
        vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        }]
    }

    /// 无头跑一帧「居中胶囊 + 固定选项表」：返回（按钮矩形、浮层 Id、本次输出）。
    #[allow(clippy::too_many_arguments)]
    fn run_pill_combo(
        ctx: &egui::Context,
        id_salt: &str,
        label: &str,
        width: f32,
        picked: &mut String,
        items: &[&str],
        top_pad: f32,
        time: f64,
        events: Vec<egui::Event>,
    ) -> (Rect, Id, egui::FullOutput) {
        let mut rect = Rect::NOTHING;
        let popup_id = std::cell::Cell::new(Id::NULL);
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(520.0, 380.0))),
                time: Some(time),
                predicted_dt: 1.0 / 60.0,
                events,
                ..Default::default()
            },
            |ui| {
                ui.set_width(320.0);
                if top_pad > 0.0 {
                    ui.add_space(top_pad);
                }
                let resp = combo_centered(ui, id_salt, label, width, |ui| {
                    for item in items {
                        combo_value(ui, &mut *picked, (*item).to_string(), item);
                    }
                });
                rect = resp.rect;
                popup_id.set(ui.make_persistent_id(id_salt).with("combo-popup"));
            },
        );
        out.textures_delta.clear();
        (rect, popup_id.get(), out)
    }

    /// 点开胶囊并跑到展开动画结束：返回（按钮矩形、浮层矩形、下一帧时刻、展开后的输出）。
    #[allow(clippy::too_many_arguments)]
    fn open_pill_combo(
        ctx: &egui::Context,
        id_salt: &str,
        label: &str,
        width: f32,
        picked: &mut String,
        items: &[&str],
        top_pad: f32,
        mut time: f64,
    ) -> (Rect, Rect, f64, egui::FullOutput) {
        let (rect, _, _) =
            run_pill_combo(ctx, id_salt, label, width, picked, items, top_pad, time, vec![]);
        let center = rect.center();
        time += 0.016;
        let _ = run_pill_combo(
            ctx,
            id_salt,
            label,
            width,
            picked,
            items,
            top_pad,
            time,
            pill_press(center),
        );
        time += 0.016;
        let _ = run_pill_combo(
            ctx,
            id_salt,
            label,
            width,
            picked,
            items,
            top_pad,
            time,
            pill_release(center),
        );
        for _ in 0..30 {
            time += 0.016;
            let _ = run_pill_combo(ctx, id_salt, label, width, picked, items, top_pad, time, vec![]);
        }
        time += 0.016;
        let (rect, popup_id, out) =
            run_pill_combo(ctx, id_salt, label, width, picked, items, top_pad, time, vec![]);
        let popup = ctx
            .memory(|m| m.area_rect(popup_id))
            .expect("点开之后该有浮层");
        (rect, popup, time + 0.016, out)
    }

    /// 收出这一帧画的所有文字：`(文字, 矩形, 是否被省略号截断)`。
    fn pill_texts(out: &egui::FullOutput) -> Vec<(String, Rect, bool)> {
        fn walk(shape: &Shape, clip: Rect, out: &mut Vec<(String, Rect, bool)>) {
            match shape {
                Shape::Text(t) => {
                    let r = Rect::from_min_size(t.pos, t.galley.size()).intersect(clip);
                    out.push((t.galley.text().to_string(), r, t.galley.elided));
                }
                Shape::Vec(v) => {
                    for s in v {
                        walk(s, clip, out);
                    }
                }
                _ => {}
            }
        }
        let mut texts = Vec::new();
        for clipped in &out.shapes {
            walk(&clipped.shape, clipped.clip_rect, &mut texts);
        }
        texts
    }

    /// 居中胶囊展开：浮层左右沿、宽度和按钮严丝合缝；菜单项字心、按钮标签字心
    /// 与胶囊中线三点共线；收起再展开位置与宽度不变。
    #[test]
    fn a_centered_combo_popup_lines_up_with_its_button() {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        install(&ctx, aicraft_core::settings::ThemeColor::default());
        let items = ["1.21.1", "1.20.1", "1.20.1-pre1"];
        let mut picked = String::new();
        let (button, popup, mut time, out) = open_pill_combo(
            &ctx, "align-short", "版本", 112.0, &mut picked, &items, 0.0, 0.0,
        );
        assert!((button.width() - 112.0).abs() < 0.5, "按钮宽度该是 112：{:?}", button);
        assert!(
            (popup.left() - button.left()).abs() <= 0.5,
            "浮层左沿该和按钮左沿对齐：浮层 {:?}，按钮 {:?}",
            popup,
            button
        );
        assert!(
            (popup.width() - button.width()).abs() <= 0.5,
            "浮层该和按钮等宽：浮层 {:?}，按钮 {:?}",
            popup,
            button
        );
        assert!(
            (popup.right() - button.right()).abs() <= 0.5,
            "浮层右沿该和按钮右沿对齐：浮层 {:?}，按钮 {:?}",
            popup,
            button
        );

        let texts = pill_texts(&out);
        for item in items {
            let rect = texts
                .iter()
                .find(|(t, _, _)| t == item)
                .unwrap_or_else(|| panic!("菜单里该有「{item}」"))
                .1;
            assert!(
                (rect.center().x - button.center().x).abs() <= 0.5,
                "菜单项「{item}」字心该落在胶囊中线 {} 上，实际 {}",
                button.center().x,
                rect.center().x
            );
        }
        let label = texts
            .iter()
            .find(|(t, _, _)| t == "版本")
            .expect("按钮上该有标签")
            .1;
        assert!(
            (label.center().x - button.center().x).abs() <= 0.5,
            "居中标签字心该落在胶囊中线 {} 上，实际 {}",
            button.center().x,
            label.center().x
        );

        // 点别处收起，等收起动画播完。
        let away = Pos2::new(480.0, 360.0);
        time += 0.016;
        let _ = run_pill_combo(&ctx, "align-short", "版本", 112.0, &mut picked, &items, 0.0, time, pill_press(away));
        time += 0.016;
        let _ = run_pill_combo(&ctx, "align-short", "版本", 112.0, &mut picked, &items, 0.0, time, pill_release(away));
        for _ in 0..30 {
            time += 0.016;
            let _ = run_pill_combo(&ctx, "align-short", "版本", 112.0, &mut picked, &items, 0.0, time, vec![]);
        }
        let (_, popup_id, _) =
            run_pill_combo(&ctx, "align-short", "版本", 112.0, &mut picked, &items, 0.0, time, vec![]);
        let open = ctx
            .data(|d| d.get_temp::<bool>(popup_id.with("combo-open")))
            .unwrap_or(false);
        assert!(!open, "点别处之后该收起");

        // 再点开：位置与宽度仍和按钮一致。
        let (button2, popup2, _, _) = open_pill_combo(
            &ctx, "align-short", "版本", 112.0, &mut picked, &items, 0.0, time + 0.016,
        );
        assert_eq!(button2, button, "收起再展开，按钮位置不该变");
        assert!(
            (popup2.left() - button2.left()).abs() <= 0.5
                && (popup2.width() - button2.width()).abs() <= 0.5,
            "收起再展开，浮层仍该与按钮左右沿对齐：浮层 {:?}，按钮 {:?}",
            popup2,
            button2
        );
    }

    /// 浮层翻到按钮上方时同样与按钮等宽、左右沿对齐。
    #[test]
    fn a_combo_flipped_up_keeps_the_same_alignment() {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        install(&ctx, aicraft_core::settings::ThemeColor::default());
        let items = ["1.21.1", "1.20.1"];
        let mut picked = String::new();
        let (button, popup, _, _) = open_pill_combo(
            &ctx, "align-flip", "全部版本", 112.0, &mut picked, &items, 300.0, 0.0,
        );
        assert!(
            (popup.bottom() - button.top()).abs() <= 1.0,
            "下面放不下时该翻到按钮上方：浮层 {:?}，按钮 {:?}",
            popup,
            button
        );
        assert!(
            (popup.left() - button.left()).abs() <= 0.5,
            "向上翻时左沿也该对齐：浮层 {:?}，按钮 {:?}",
            popup,
            button
        );
        assert!(
            (popup.width() - button.width()).abs() <= 0.5,
            "向上翻时也该和按钮等宽：浮层 {:?}，按钮 {:?}",
            popup,
            button
        );
    }

    /// 超长选项不能把浮层撑宽：文字在行内单行截断（带省略号）、留在浮层里，
    /// 整行仍可点，点下去写回完整选项文本。
    #[test]
    fn long_items_are_truncated_inside_the_popup_instead_of_widening_it() {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        install(&ctx, aicraft_core::settings::ThemeColor::default());
        let long = "1.21.1-super-long-snapshot-version-2026.12.20";
        let items = ["1.21.1", long];
        let mut picked = String::new();
        let (button, popup, mut time, out) = open_pill_combo(
            &ctx, "align-long", "全部版本", 112.0, &mut picked, &items, 0.0, 0.0,
        );
        assert!(
            (popup.left() - button.left()).abs() <= 0.5,
            "长选项不该挪动浮层左沿：浮层 {:?}，按钮 {:?}",
            popup,
            button
        );
        assert!(
            (popup.width() - button.width()).abs() <= 0.5,
            "长选项不该把浮层撑宽：浮层 {:?}，按钮 {:?}",
            popup,
            button
        );
        assert!(
            (popup.right() - button.right()).abs() <= 0.5,
            "长选项不该让浮层右沿探出去：浮层 {:?}，按钮 {:?}",
            popup,
            button
        );

        let texts = pill_texts(&out);
        let (_, rect, elided) = texts
            .iter()
            .find(|(t, _, _)| t == long)
            .expect("长选项该画出来")
            .clone();
        assert!(elided, "超长选项该被截断（带省略号）");
        assert!(
            rect.left() >= popup.left() && rect.right() <= popup.right() + 0.01,
            "截断后的文字该留在浮层里：文字 {:?}，浮层 {:?}",
            rect,
            popup
        );
        assert!(
            (rect.center().x - button.center().x).abs() <= 0.5,
            "截断后的选项字心仍该居中：文字 {:?}，按钮 {:?}",
            rect,
            button
        );
        // 行高没被压扁：仍是一行正常高度。
        assert!(rect.height() >= 12.0, "截断后行高不该塌掉：{:?}", rect);

        // 点长选项这一行：选中的是完整文本。
        let center = rect.center();
        time += 0.016;
        let _ = run_pill_combo(&ctx, "align-long", "全部版本", 112.0, &mut picked, &items, 0.0, time, pill_press(center));
        time += 0.016;
        let _ = run_pill_combo(&ctx, "align-long", "全部版本", 112.0, &mut picked, &items, 0.0, time, pill_release(center));
        assert_eq!(picked, long, "点截断后的长选项该写回完整文本");
    }

    /// 居中标签在整颗胶囊里居中，但不压到箭头：稍长的标签贴着最小缝往左让，
    /// 再长就截断，左边不越过内边距、右边不越过箭头前的缝。
    #[test]
    fn a_long_centered_label_keeps_clear_of_the_arrow() {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        install(&ctx, aicraft_core::settings::ThemeColor::default());
        let spacing = ctx.style_of(egui::Theme::Light).spacing.clone();
        let pad = spacing.button_padding.x;
        let arrow = spacing.icon_width;

        // 稍长：五个字放不进居中所需的对称余量，贴着最小缝往左让。
        let mut picked = String::new();
        let (button, _, time, out) = open_pill_combo(
            &ctx, "align-long-label", "全部加载器", 112.0, &mut picked, &["Fabric", "Forge"], 0.0, 0.0,
        );
        let texts = pill_texts(&out);
        let label = texts
            .iter()
            .find(|(t, _, _)| t == "全部加载器")
            .expect("按钮上该有标签")
            .clone();
        let arrow_left = button.right() - pad - arrow;
        assert!(
            label.1.left() >= button.left() + pad - 0.5,
            "标签不该越过左内边距：标签 {:?}，按钮 {:?}",
            label.1,
            button
        );
        assert!(
            label.1.right() <= arrow_left - CENTER_MIN_GAP + 0.5,
            "标签不该压到箭头前的缝（至少留 {}）：标签 {:?}，箭头左沿 {}",
            CENTER_MIN_GAP,
            label.1,
            arrow_left
        );
        assert!(
            label.1.right() >= arrow_left - CENTER_MIN_GAP - 0.5,
            "放不下居中时该贴着最小缝往左让，而不是退回顶格：标签 {:?}，箭头左沿 {}",
            label.1,
            arrow_left
        );
        assert!(
            label.1.center().x < button.center().x,
            "五个字的标签在 112 宽里只能略偏左：标签 {:?}，按钮 {:?}",
            label.1,
            button
        );

        // 再长：单行截断（带省略号），仍不压箭头、不越出胶囊。
        let long_label = "安装到一个非常非常长的实例名字";
        let (button, _, _, out) = open_pill_combo(
            &ctx, "align-trunc-label", long_label, 112.0, &mut picked, &["Fabric", "Forge"], 0.0, time + 0.016,
        );
        let texts = pill_texts(&out);
        let label = texts
            .iter()
            .find(|(t, _, _)| t == long_label)
            .expect("按钮上该有标签")
            .clone();
        assert!(label.2, "超长标签该被截断（带省略号）");
        assert!(
            label.1.left() >= button.left() + pad - 0.5,
            "截断后的标签不该越过左内边距：标签 {:?}，按钮 {:?}",
            label.1,
            button
        );
        assert!(
            label.1.right() <= arrow_left - CENTER_MIN_GAP + 0.5,
            "截断后的标签不该压到箭头前的缝：标签 {:?}，箭头左沿 {}",
            label.1,
            arrow_left
        );
    }
}
