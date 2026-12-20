//! 模组「检查更新 / 更新下载」共用的悬浮任务窗口（AICraft Launcher 自有风格）。
//!
//! 外观：一枚不透明的白色圆角面板（实底防透字），顶部一条细薄荷强调线；头部左侧是
//! 浅薄荷圆角图标块（自绘循环更新箭头），右侧两行：主标题「模组更新检查」/「模组更新」
//! 与浅薄荷状态胶囊「正在检查更新 · k / N」；右上是自绘圆头短横线的最小化图标键。
//! 列表是圆角行卡片（活动行浅薄荷底、完成行浅灰蓝底加对勾、失败行浅红底），行内
//! 文件名 + 百分比/状态小标签 + 细圆角进度条；底栏左侧是速度读数胶囊，右侧是弹窗
//! 同款按钮（「取消」次按钮悬停转薄荷绿；完成停留时是薄荷实心「关闭」）。点最小化后
//! 大窗口收起，在左栏左下角留一枚同风格的两行任务徽标（标题 + k / N + 进度环/细条），
//! 宽度随左栏宽度自适应、绝不横向越过左栏，点击恢复。
//!
//! 状态机（[`TaskView`] / [`TaskController`]）与绘制分开：所有计时都由调用方
//! 传入的 egui 时间（秒）驱动，不依赖真实 `sleep`，方便无头测试。

use aicraft_core::cancel::CancelToken;
use aicraft_core::modupdate::FileProgress;
use eframe::egui;

use crate::theme;

/// 窗口逻辑宽度。
pub const WINDOW_W: f32 = 520.0;
/// 窗口逻辑高度：头部 48 + 间距 12 + 列表 240（正好放下四整行卡片）+ 间距 12 + 底栏 34 + 上下内边距 44。
pub const WINDOW_H: f32 = 390.0;
/// 全部完成后的停留时长（秒）：先让用户看到完成态，再收起。
pub const COMPLETION_HOLD_SECS: f32 = 0.75;
/// 窗口/徽标淡入时长（秒）；`animate_ui = false` 时直接跳过。
pub const APPEAR_SECS: f32 = 0.14;
/// 大窗口 ⇄ 左下角徽标 的变形过渡时长（秒）。
///
/// 0.28s：比出现淡入（0.14s）长一倍，让「卡片飞行」看得清；又短于完成停留（0.75s），
/// 不会拖慢操作。`animate_ui = false` 时不做过渡，点箭头 / 点徽标直接落到终态。
pub const MORPH_SECS: f32 = 0.28;
/// 过渡里「旧内容」的淡出进度段：进度 0 → 0.30 之间由不透明平滑淡到全透明。
/// 卡片此时才收掉约一成（cubic ease-in-out 在 0.30 处缓动值 0.108），大窗口内容
/// 先淡出、卡片再明显缩小，文字不会挤在变小的卡片里。
const MORPH_FADE_OUT_END: f32 = 0.30;
/// 过渡里「新内容」的淡入起点：进度 0.50 → 1.0 之间由全透明平滑升到不透明。
/// 此时卡片已走过缓动的大半（0.50 → 0.50、0.70 → 0.892、0.80 → 0.968），
/// 徽标内容在卡片接近徽标形态时才浮现，大窗口内容在卡片接近窗口尺寸时才浮现。
const MORPH_FADE_IN_START: f32 = 0.50;
/// 窗口离启动器内容区边缘的最小留白（逻辑像素）。
pub const CONTENT_MARGIN: f32 = 12.0;
/// 左下角徽标的高度（两行：标题 + 进度数字/细条）。
pub const BADGE_H: f32 = 56.0;
/// 徽标离左栏左/下边缘的距离；右边也留同样的距离，徽标不越过左栏。
pub const BADGE_MARGIN: f32 = 12.0;
/// 徽标宽度上限：管理页左栏 178 减去两边距 = 154。
pub const BADGE_MAX_W: f32 = 154.0;
/// 徽标宽度下限：左栏窄到放不下两边距时也至少留这么宽（仍夹在内容区内）。
pub const BADGE_MIN_W: f32 = 96.0;

/// 检查阶段的窗口标题。
pub const TITLE_CHECK: &str = "模组更新检查";
/// 更新下载阶段的窗口标题。
pub const TITLE_UPDATE: &str = "模组更新";
/// 模组下载（资源下载页点「下载」）的窗口/徽标标题。
pub const TITLE_DOWNLOAD: &str = "模组下载";

const WINDOW_PAD: f32 = 22.0;
const WINDOW_RADIUS: u8 = 16;
const HEADER_H: f32 = 48.0;
const HEADER_GAP: f32 = 12.0;
/// 底栏高度：与弹窗按钮（`theme::DIALOG_BUTTON_HEIGHT`）同高。
const FOOTER_H: f32 = 34.0;
const FOOTER_GAP: f32 = 12.0;
const ICON_SIZE: f32 = 42.0;
const ICON_RADIUS: u8 = 12;
const ROW_H: f32 = 52.0;
const ROW_GAP: f32 = 8.0;
const ROW_PAD_X: f32 = 12.0;
/// 行内文字行的垂直中心（相对行卡片顶边）。
const ROW_TEXT_CY: f32 = 21.0;
/// 行内进度条底边离行卡片底边的距离。
const ROW_BAR_BOTTOM: f32 = 10.0;
const ROW_GLYPH_BOX: f32 = 18.0;
const ROW_GLYPH_GAP: f32 = 8.0;
/// 行内进度条高度。
const BAR_H: f32 = 4.0;
const MIN_W: f32 = 32.0;
const MIN_H: f32 = 32.0;
const CANCEL_W: f32 = 88.0;
const PILL_H: f32 = 21.0;
const PILL_PAD_L: f32 = 10.0;
const PILL_PAD_R: f32 = 11.0;
const PILL_GLYPH_W: f32 = 10.0;
const PILL_GLYPH_GAP: f32 = 5.0;
const SPEED_H: f32 = 28.0;
const SPEED_PAD_L: f32 = 11.0;
const SPEED_PAD_R: f32 = 12.0;
const SPEED_ICON_W: f32 = 12.0;
/// 速度显示的固定刷新周期：每隔这么久才重新算一次窗口平均并更新显示值。
///
/// 约每秒一次：底栏数字不会跟着 30–50ms 一次的字节回调（以及每帧重绘）来回跳。
const SPEED_REFRESH_SECS: f64 = 0.8;
/// 开始收到字节后第一次给出速度读数的等待时间（首窗）：比常规刷新短，别让「0 B/s」挂太久。
const SPEED_FIRST_SECS: f64 = 0.3;
/// 超过这么久没有收到新的字节，速度就按 0 显示（传输结束 / 停住了）。
const SPEED_STALE_SECS: f64 = 0.9;
/// 速度平滑系数：每个刷新周期里，新窗口平均占四成，上一次显示值占六成。
const SPEED_SMOOTHING: f64 = 0.4;
const BADGE_RING_R: f32 = 10.0;
const BADGE_RADIUS: u8 = theme::RADIUS_CARD;
const BADGE_PAD_X: f32 = 10.0;
const BADGE_PAD_Y: f32 = 6.0;
/// 进度环外沿与右侧文字列之间的空隙。
const BADGE_RING_GAP: f32 = 8.0;
const BADGE_BAR_H: f32 = 4.0;
const BADGE_TITLE_SIZE: f32 = 11.0;
const BADGE_PROGRESS_SIZE: f32 = 10.5;

/// 大窗口的投影：向下 10、模糊 32、黑色 30/255。
const WINDOW_SHADOW: egui::epaint::Shadow = egui::epaint::Shadow {
    offset: [0, 10],
    blur: 32,
    spread: 0,
    color: egui::Color32::from_black_alpha(30),
};
/// 左下角徽标的投影：向下 4、模糊 16、黑色 24/255（比窗口轻，贴着左栏不喧宾夺主）。
const BADGE_SHADOW: egui::epaint::Shadow = egui::epaint::Shadow {
    offset: [0, 4],
    blur: 16,
    spread: 0,
    color: egui::Color32::from_black_alpha(24),
};

/// 悬浮任务窗口与左下角徽标的底色：实色不透明，不跟随壁纸透明度。
///
/// `theme::card_fill()` 会按 `ALPHA_CARD` 变半透明（贴在页面上的卡片这样才融得进壁纸），
/// 但悬浮在管理页之上的任务窗口若也透，底下的模组列表、图标和文字会透上来叠字。
/// 这里固定用 `theme::CARD`（纯白，alpha = 255），层次交给图标块、状态胶囊、行卡片与
/// 阴影去做；淡入动画由 `ui.set_opacity` 单独负责。
pub const WINDOW_FILL: egui::Color32 = theme::CARD;

/// 任务种类：检查更新 / 更新下载 / 模组下载。
///
/// `Update` 与 `Download` 共用同一套「按文件下载字节推进」的阶段逻辑（行进度、速度、
/// 成功行移出、完成停留），只在文案与起始形态上不同：`Download` 默认最小化在左下角徽标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskKind {
    Check,
    Update,
    /// 模组下载（资源下载页点「下载」）：默认缩在左下角，点徽标展开。
    Download,
}

/// 绘制一帧后交回给调用方的动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskAction {
    /// 完成停留时间到了，或结果已经收下：把窗口/徽标收起。
    Close,
    /// 点了「取消 / 关闭」按钮。
    Cancel,
}

/// 取消/收起的结果，`App` 据此清理 `manage::State` 与全局 `busy`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelOutcome {
    /// 正在跑的任务被取消：令牌已置位、代号已推进、视图已收起。
    Cancelled(TaskKind),
    /// 完成停留期间收起窗口（后台已经结束，没有令牌可置位）。
    Dismissed,
    /// 当前没有任务。
    None,
}

/// 更新阶段一行的初始信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskFile {
    pub filename: String,
    pub total_bytes: Option<u64>,
}

/// 窗口里的一行。
#[derive(Debug, Clone, PartialEq)]
pub struct TaskRow {
    pub filename: String,
    /// 这一行自己的完成度（0.0–1.0）：检查阶段来自 core 的文件进度事件，
    /// 更新阶段来自真实下载字节 / 文件大小。
    pub fraction: f32,
    /// 这一行是否已经结束（成功、认不出、读不了都算；失败也算结束）。
    pub done: bool,
    /// 更新失败（只在更新阶段出现；条画成警示色）。
    pub failed: bool,
    /// 更新阶段这一版文件的总字节数（Modrinth 没给就是 None）。
    pub total_bytes: Option<u64>,
    /// 更新阶段已经成功更新完毕、从窗口下载列表里移除（不再绘制）。
    ///
    /// 只影响「画不画这一行」：后台事件的 `index` 仍是这一行在 `rows` 里的原始序号，
    /// `active`、`done_count`、`overall_fraction`、状态行的 `k / N` 照旧按全部 N 行算，
    /// 所以进度不会因为行消失而倒退或跳变。检查阶段永远是 `false`（扫描过的文件
    /// 留在列表里显示「完成」）；更新失败的行也永远是 `false`（失败要留着警示）。
    pub dismissed: bool,
}

/// 下载速度表：按固定节奏刷新显示值，而不是每个字节回调都改数字。
///
/// 字节数用「当前文件 `.part` 的累计长度」：换文件时把上一个文件的字节并入
/// 基数、当前文件归零，总字节数保持连续，所以速度不会在换文件那一瞬间归零。
///
/// 显示值只在「刷新点」变化：开始收到字节后 [`SPEED_FIRST_SECS`] 给第一次读数，
/// 之后每 [`SPEED_REFRESH_SECS`] 一次。每个窗口累计真实新增字节数，用「新增字节 /
/// 实际经过时间」算窗口平均（windowed average），再与上一次显示值做指数平滑
/// （[`SPEED_SMOOTHING`]）；首窗直接用窗口平均。两次刷新之间无论来多少条字节回调、
/// 重绘多少帧，[`speed_at`](Self::speed_at) 都返回同一个数——底栏数字约每秒只变一次。
///
/// 停顿超过 [`SPEED_STALE_SECS`] 没有新字节就归 `0 B/s`（只归零一次）；停顿后重新收到
/// 字节时按首窗尽快重新测速。`begin_file` / `end_file` 只把字节并进基数，不重置刷新节奏
/// 与当前窗口，跨文件的总速率平滑延续。
#[derive(Debug, Clone, Default)]
pub struct SpeedMeter {
    /// 已结束文件累计的字节（基数）。
    base_bytes: u64,
    /// 当前文件已落盘的字节（`.part` 累计长度）。
    current_bytes: u64,
    /// 最近一次见到的总字节（基数 + 当前文件）；新增字节 = 新总数 − 这个值。
    last_total: u64,
    /// 最近一次真正收到「新增字节」的时刻（停顿判定用）。
    last_growth_at: Option<f64>,
    /// 当前统计窗口的起点时刻（首窗从第一次收到字节算起，之后每个刷新点是下一窗的起点）。
    window_started_at: Option<f64>,
    /// 当前统计窗口起点时的总字节。
    window_start_bytes: u64,
    /// 下一次允许更新显示值的时刻。
    next_publish_at: Option<f64>,
    /// 已发布的显示值（字节/秒）；首窗发布之前为 0。
    published_bps: f64,
    /// 是否已经发布过至少一次（决定是直接用窗口平均还是与上一次显示值平滑）。
    has_published: bool,
}

impl SpeedMeter {
    /// 开始下一个文件：当前文件字节并入基数（总字节不变），当前文件归零。
    ///
    /// 刷新节奏、当前统计窗口与已发布的显示值都不重置：新文件的新增字节继续进入
    /// 同一个窗口，跨文件的总速率平滑延续。
    pub fn begin_file(&mut self) {
        self.base_bytes = self.base_bytes.saturating_add(self.current_bytes);
        self.current_bytes = 0;
        // 总字节保持连续（正常情况下两者相等；字节数回退的极端情况也不让基准倒退）。
        self.last_total = self.last_total.max(self.base_bytes);
    }

    /// 结束当前文件：把它已下载的字节并入基数，总速率与刷新节奏延续。
    pub fn end_file(&mut self) {
        self.base_bytes = self.base_bytes.saturating_add(self.current_bytes);
        self.current_bytes = 0;
        self.last_total = self.last_total.max(self.base_bytes);
    }

    /// 收到当前文件已落盘的字节数（`.part` 长度）以及当时的秒数。
    ///
    /// 只有「总字节增加」的回调才计入窗口；到了刷新点（`now >= next_publish_at`）才
    /// 发布新显示值：窗口平均 = 本窗口新增字节 / 实际经过时间，再与上一次显示值平滑。
    pub fn observe(&mut self, bytes: u64, now: f64) {
        if !now.is_finite() {
            return;
        }
        self.current_bytes = bytes;
        let total = self.base_bytes.saturating_add(bytes);
        if total <= self.last_total {
            // 没有新增字节（同一时刻的重复回调、或字节数回退）：不改基准、不发布新值。
            return;
        }
        let before = self.last_total;
        self.last_total = total;
        // 停顿超过 SPEED_STALE_SECS 后显示值已经归零：这一批新字节当作重新起测，走首窗。
        let stalled = self
            .last_growth_at
            .is_some_and(|at| now - at > SPEED_STALE_SECS);
        if stalled || self.window_started_at.is_none() {
            self.window_started_at = Some(now);
            self.window_start_bytes = before;
            self.next_publish_at = Some(now + SPEED_FIRST_SECS);
            self.published_bps = 0.0;
            self.has_published = false;
        }
        // 时间倒退的异常样本不把「最近增长时刻」往回拨。
        self.last_growth_at = Some(match self.last_growth_at {
            Some(at) if at > now => at,
            _ => now,
        });
        let Some(next_publish_at) = self.next_publish_at else {
            return;
        };
        if now < next_publish_at {
            return;
        }
        let started = self.window_started_at.unwrap_or(now);
        let elapsed = now - started;
        if elapsed <= 0.0 {
            return;
        }
        let added = self.last_total.saturating_sub(self.window_start_bytes) as f64;
        let window_bps = added / elapsed;
        self.published_bps = if self.has_published {
            self.published_bps * (1.0 - SPEED_SMOOTHING) + window_bps * SPEED_SMOOTHING
        } else {
            // 首读（或停顿后重新测速）：直接用首窗平均，不拿已归零的旧值参与平滑。
            window_bps
        };
        self.has_published = true;
        // 下一个窗口从本次刷新点重新累计（本窗口的字节已计入平均，不重复计）。
        self.window_started_at = Some(now);
        self.window_start_bytes = self.last_total;
        self.next_publish_at = Some(now + SPEED_REFRESH_SECS);
    }

    /// `now` 这一刻该显示的速度：两次刷新之间恒为上一次发布的值；
    /// 超过 [`SPEED_STALE_SECS`] 没有收到新字节则按 0 算（首读发布前也是 0）。
    pub fn speed_at(&self, now: f64) -> f64 {
        if !now.is_finite() {
            return 0.0;
        }
        match self.last_growth_at {
            Some(at) if now >= at && now - at <= SPEED_STALE_SECS => self.published_bps.max(0.0),
            _ => 0.0,
        }
    }
}

/// 把字节/秒写成给人看的速率：`0 B/s`、`512 B/s`、`1.5 KB/s`、`2.50 MB/s`。
pub fn format_speed(bps: f64) -> String {
    if !bps.is_finite() || bps <= 0.5 {
        return "0 B/s".to_string();
    }
    if bps < 1024.0 {
        return format!("{bps:.0} B/s");
    }
    let kb = bps / 1024.0;
    if kb < 1024.0 {
        return format!("{kb:.1} KB/s");
    }
    let mb = kb / 1024.0;
    if mb < 1024.0 {
        return format!("{mb:.2} MB/s");
    }
    format!("{:.2} GB/s", mb / 1024.0)
}

/// 大窗口在启动器内容区里的矩形：居中，宽高夹在内容区内并留一圈边距。
pub fn window_rect(content: egui::Rect) -> egui::Rect {
    let avail_w = (content.width() - 2.0 * CONTENT_MARGIN).max(0.0);
    let avail_h = (content.height() - 2.0 * CONTENT_MARGIN).max(0.0);
    let w = WINDOW_W.min(avail_w);
    let h = WINDOW_H.min(avail_h);
    let x = (content.center().x - w * 0.5).clamp(content.left(), (content.right() - w).max(content.left()));
    let y = (content.center().y - h * 0.5).clamp(content.top(), (content.bottom() - h).max(content.top()));
    egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h))
}

/// 左下角任务徽标的矩形：贴左栏左下角、宽度随左栏宽度自适应，绝不横向越过左栏。
///
/// `nav_width` 是当前左栏（侧边栏）的逻辑宽度：管理页 178、主界面 146（账户页 178）。
/// 徽标左右各留 `BADGE_MARGIN`，所以宽 = 左栏宽 − 2×边距，封顶 `BADGE_MAX_W`、
/// 保底 `BADGE_MIN_W`（178 → 154、146 → 122）。左栏窄到连保底宽度都放不下时，
/// 至少夹在内容区内，不溢出窗口。
pub fn badge_rect(content: egui::Rect, nav_width: f32) -> egui::Rect {
    let col_w = nav_width.max(0.0).min(content.width());
    let w = if col_w >= BADGE_MIN_W {
        (col_w - 2.0 * BADGE_MARGIN).max(BADGE_MIN_W).min(col_w)
    } else {
        BADGE_MIN_W
    };
    let w = w.min(BADGE_MAX_W).min(content.width());
    let h = BADGE_H.min(content.height());
    let x = (content.left() + BADGE_MARGIN).min((content.right() - w).max(content.left()));
    let y = (content.bottom() - BADGE_MARGIN - h).max(content.top());
    egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h))
}

/// 大窗口 ⇄ 左下角徽标 的变形过渡方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MorphDir {
    /// 缩小：大窗口 → 左下角徽标。
    Minimizing,
    /// 放大：左下角徽标 → 大窗口。
    Restoring,
}

/// 大窗口 ⇄ 左下角徽标 的变形过渡状态（只在 `animate_ui = true` 时产生）。
///
/// 画面是一张实底卡片从 `from` 飞向目标矩形（目标每帧按当前内容区 / 左栏宽度实时算：
/// 缩小时是 `badge_rect(content, nav_width)`，放大时是 `window_rect(content)`），
/// 矩形 / 圆角 / 投影按 [`morph_ease`] 插值，内容交叉淡化。
#[derive(Debug, Clone, Copy, PartialEq)]
struct Morph {
    dir: MorphDir,
    /// 过渡开始时刻（`ctx.input(|i| i.time)`，秒）。
    started: f64,
    /// 起点矩形：缩小时是点击那一刻的大窗口 rect；放大时是点击那一刻的徽标 rect。
    from: egui::Rect,
}

impl Morph {
    /// 线性进度 0..=1（时间到 `MORPH_SECS` 为 1，之后夹在 1）。
    fn progress(&self, now: f64) -> f32 {
        (((now - self.started) / MORPH_SECS as f64).clamp(0.0, 1.0)) as f32
    }

    /// 目标矩形：缩小 → 徽标 rect（随当前左栏宽度变）；放大 → 大窗口 rect（随当前内容区变）。
    fn target(&self, content: egui::Rect, nav_width: f32) -> egui::Rect {
        match self.dir {
            MorphDir::Minimizing => badge_rect(content, nav_width),
            MorphDir::Restoring => window_rect(content),
        }
    }
}

/// 过渡进度 `p`（0..=1，线性时间）→ 缓动后的进度：cubic ease-in-out。
///
/// 前段 `4p³` 从静止缓慢起步，后段 `1 − (2−2p)³/2` 缓慢刹停；`ease(0.5) = 0.5`、
/// `ease(p) + ease(1−p) = 1`（放大与缩小的轨迹互为镜像），两端速度为零、中间最快。
pub fn morph_ease(p: f32) -> f32 {
    let p = p.clamp(0.0, 1.0);
    if p < 0.5 {
        4.0 * p * p * p
    } else {
        1.0 - (-2.0 * p + 2.0).powi(3) * 0.5
    }
}

/// 三次平滑 `3x² − 2x³`：把 0..1 的线性段变成两端平、中间快的不透明度曲线。
fn smoothstep(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// 过渡里旧内容的不透明度：进度 0 → `MORPH_FADE_OUT_END` 之间由 1 平滑降到 0，之后恒为 0。
fn morph_fade_out(p: f32) -> f32 {
    1.0 - smoothstep(p / MORPH_FADE_OUT_END)
}

/// 过渡里新内容的不透明度：进度 `MORPH_FADE_IN_START` → 1.0 之间由 0 平滑升到 1，之前恒为 0。
fn morph_fade_in(p: f32) -> f32 {
    smoothstep((p - MORPH_FADE_IN_START) / (1.0 - MORPH_FADE_IN_START))
}

/// 两个矩形的逐坐标线性插值（左上角与右下角各自 lerp）：`e = 0` 精确等于 `from`，`e = 1` 等于 `to`。
///
/// 位置与尺寸同时过渡：缩小时左边向左、底边向下、右边向左、顶边向下，宽高一路收缩；
/// 放大时反过来。矩形四角始终落在两个端点的凸包内，卡片不会飞出内容区。
fn lerp_rect(from: egui::Rect, to: egui::Rect, e: f32) -> egui::Rect {
    let lerp = |a: f32, b: f32| a + (b - a) * e;
    egui::Rect::from_min_max(
        egui::pos2(lerp(from.min.x, to.min.x), lerp(from.min.y, to.min.y)),
        egui::pos2(lerp(from.max.x, to.max.x), lerp(from.max.y, to.max.y)),
    )
}

/// 变形中卡片的圆角：`from` → `to` 按缓动值插值取整（16 → 14，中途经过 15）。
fn lerp_radius(from: u8, to: u8, e: f32) -> egui::CornerRadius {
    let r = (from as f32 + (to as f32 - from as f32) * e).round().clamp(0.0, 255.0) as u8;
    egui::CornerRadius::same(r)
}

/// 变形中卡片的投影：偏移 / 模糊 / 透明度按缓动值插值取整（窗口的深投影 → 徽标的轻投影）。
fn lerp_shadow(
    from: egui::epaint::Shadow,
    to: egui::epaint::Shadow,
    e: f32,
) -> egui::epaint::Shadow {
    let lerp = |a: f32, b: f32| a + (b - a) * e;
    egui::epaint::Shadow {
        offset: [
            lerp(from.offset[0] as f32, to.offset[0] as f32).round() as i8,
            lerp(from.offset[1] as f32, to.offset[1] as f32).round() as i8,
        ],
        blur: lerp(from.blur as f32, to.blur as f32).round() as u8,
        spread: lerp(from.spread as f32, to.spread as f32).round() as u8,
        color: egui::Color32::from_black_alpha(
            lerp(from.color.a() as f32, to.color.a() as f32).round() as u8,
        ),
    }
}

/// 大窗口右上角最小化图标键的矩形（32×32 圆角悬浮底，也用于测试点击）。
pub fn minimize_button_rect(window: egui::Rect) -> egui::Rect {
    let inner = window.shrink(WINDOW_PAD);
    let size = egui::vec2(MIN_W, MIN_H);
    egui::Rect::from_min_size(
        egui::pos2(inner.right() - size.x, inner.top() + (HEADER_H - size.y) * 0.5),
        size,
    )
}

/// 头部左侧的浅薄荷圆角图标块（42×42，圆角 12）。
pub fn header_icon_rect(window: egui::Rect) -> egui::Rect {
    let inner = window.shrink(WINDOW_PAD);
    egui::Rect::from_min_size(
        egui::pos2(inner.left(), inner.top() + (HEADER_H - ICON_SIZE) * 0.5),
        egui::vec2(ICON_SIZE, ICON_SIZE),
    )
}

/// 大窗口底栏右侧「取消 / 关闭」按钮的矩形（88×34，与弹窗按钮同高）。
pub fn cancel_button_rect(window: egui::Rect) -> egui::Rect {
    let inner = window.shrink(WINDOW_PAD);
    let size = egui::vec2(CANCEL_W, FOOTER_H);
    egui::Rect::from_min_size(
        egui::pos2(inner.right() - size.x, inner.bottom() - size.y),
        size,
    )
}

/// 文件列表区域：头部之下，底栏（连同分隔线）之上。
pub fn list_rect(window: egui::Rect) -> egui::Rect {
    let inner = window.shrink(WINDOW_PAD);
    let top = inner.top() + HEADER_H + HEADER_GAP;
    let bottom = (inner.bottom() - FOOTER_H - FOOTER_GAP).max(top);
    egui::Rect::from_min_max(egui::pos2(inner.left(), top), egui::pos2(inner.right(), bottom))
}

/// 一个任务视图的完整状态。
#[derive(Debug, Clone)]
pub struct TaskView {
    kind: TaskKind,
    generation: u64,
    rows: Vec<TaskRow>,
    /// 当前活动行：检查阶段是第一个未完成的行，更新阶段是正在下载的行。
    active: usize,
    /// 上一次自动滚动到的活动行（避免每帧把用户手动滚走的列表又拽回来）。
    scrolled_to: usize,
    /// 列表是否仍自动跟随活动行。新任务默认 `true`：活动行不在视口里时自动滚过去。
    ///
    /// 用户一旦在任务列表里主动滚动——指针在列表视口内的滚轮 / 触控板纵向滚动，或按住右侧
    /// 滚动条轨道（点击跳转 / 拖动）——就置为 `false`，把滚动控制权交还用户：此后无论进度事件、
    /// 活动行推进、成功行移出列表，都不再自动滚动，也不会因为用户恰好滚回活动行而自动恢复。
    /// 只有任务结束、新任务开始（`TaskView::new`）才重新回到 `true`；最小化 / 恢复、切分栏不重置。
    pub follow_active: bool,
    finishing: bool,
    finish_started: Option<f64>,
    appear_started: Option<f64>,
    /// 是否已最小化到左下角徽标。
    pub minimized: bool,
    /// 大窗口 ⇄ 左下角徽标 的变形过渡；`None` 表示不在过渡中。
    ///
    /// 语义约定：`minimized` 只在**停在**徽标形态时为 `true`——
    /// 缩小过渡期间仍是 `false`（还没落到徽标），过渡走完才置 `true`；
    /// 放大过渡一开始就置回 `false`（目标已是大窗口）。因此任务在缩小途中完成时
    /// `TaskController::finish_or_drop` 看到的是「未最小化」→ 走 `finish()` 完成停留：
    /// 卡片继续飞到徽标、在徽标上展示完成态，停留到期后由 `draw` 返回 `Close` 收起；
    /// 而已经停在徽标（`minimized == true`）时完成仍直接收起视图，与原行为一致。
    morph: Option<Morph>,
    speed: SpeedMeter,
}

impl TaskView {
    /// 新建一个「检查更新」视图。
    pub fn check(generation: u64, filenames: Vec<String>) -> Self {
        Self::new(
            TaskKind::Check,
            generation,
            filenames
                .into_iter()
                .map(|filename| TaskFile {
                    filename,
                    total_bytes: None,
                })
                .collect(),
        )
    }

    /// 新建一个「更新下载」视图。
    pub fn update(generation: u64, files: Vec<TaskFile>) -> Self {
        Self::new(TaskKind::Update, generation, files)
    }

    /// 新建一个「模组下载」视图：默认最小化在左下角徽标（不闪大窗口，淡入沿用 APPEAR_SECS）。
    pub fn download(generation: u64, files: Vec<TaskFile>) -> Self {
        let mut view = Self::new(TaskKind::Download, generation, files);
        view.minimized = true;
        view
    }

    /// 是不是「按下载字节推进」的那一类（更新下载 / 模组下载）：行进度来自真实字节、
    /// 成功行立即移出列表、底栏显示速度胶囊、完成时把没失败的行移出。
    /// 检查阶段不是：逐文件扫描进度、不显示速度、扫描过的行留在列表里。
    fn is_download_stage(&self) -> bool {
        matches!(self.kind, TaskKind::Update | TaskKind::Download)
    }

    fn new(kind: TaskKind, generation: u64, files: Vec<TaskFile>) -> Self {
        let rows = files
            .into_iter()
            .map(|file| TaskRow {
                filename: file.filename,
                fraction: 0.0,
                done: false,
                failed: false,
                total_bytes: file.total_bytes,
                dismissed: false,
            })
            .collect();
        Self {
            kind,
            generation,
            rows,
            active: 0,
            scrolled_to: usize::MAX,
            follow_active: true,
            finishing: false,
            finish_started: None,
            appear_started: None,
            minimized: false,
            morph: None,
            speed: SpeedMeter::default(),
        }
    }

    pub fn kind(&self) -> TaskKind {
        self.kind
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn done_count(&self) -> usize {
        self.rows.iter().filter(|row| row.done).count()
    }

    /// 已经进入「全部完成、停留展示」的阶段。
    pub fn is_finishing(&self) -> bool {
        self.finishing
    }

    /// 还在跑（没进入完成停留）。
    pub fn is_running(&self) -> bool {
        !self.finishing
    }

    /// 是否正在大窗口 ⇄ 左下角徽标 的变形过渡中。
    pub fn is_morphing(&self) -> bool {
        self.morph.is_some()
    }

    /// 状态行里的 `k`：检查阶段是当前（已完成 + 1）的文件序号，更新阶段是正在
    /// 下载的那一行；完成停留时恒为 N。0 个文件时是 0。
    pub fn progress_k(&self) -> usize {
        let n = self.rows.len();
        if n == 0 {
            return 0;
        }
        if self.finishing {
            return n;
        }
        match self.kind {
            TaskKind::Check => (self.done_count() + 1).min(n),
            TaskKind::Update | TaskKind::Download => (self.active + 1).min(n),
        }
    }

    /// 整体完成度（0.0–1.0）：各行进度的平均值，徽标进度环和进度条用。
    pub fn overall_fraction(&self) -> f32 {
        let n = self.rows.len();
        if n == 0 {
            return 1.0;
        }
        let sum: f32 = self
            .rows
            .iter()
            .map(|row| row.fraction.clamp(0.0, 1.0))
            .sum();
        (sum / n as f32).clamp(0.0, 1.0)
    }

    /// 窗口主标题：检查阶段「模组更新检查」，更新阶段「模组更新」，模组下载「模组下载」。
    pub fn title(&self) -> &'static str {
        match self.kind {
            TaskKind::Check => TITLE_CHECK,
            TaskKind::Update => TITLE_UPDATE,
            TaskKind::Download => TITLE_DOWNLOAD,
        }
    }

    /// 状态胶囊里的文字：`正在检查更新 · k / N`、`检查完成 · N / N`、
    /// `正在更新模组 · k / N`、`更新完成 · N / N`、`正在下载模组 · k / N`、`下载完成 · N / N`。
    pub fn status_text(&self) -> String {
        let n = self.rows.len();
        match (self.kind, self.finishing) {
            (TaskKind::Check, false) => {
                format!("正在检查更新 · {} / {}", self.progress_k(), n)
            }
            (TaskKind::Check, true) => format!("检查完成 · {n} / {n}"),
            (TaskKind::Update, false) => {
                format!("正在更新模组 · {} / {}", self.progress_k(), n)
            }
            (TaskKind::Update, true) => format!("更新完成 · {n} / {n}"),
            (TaskKind::Download, false) => {
                format!("正在下载模组 · {} / {}", self.progress_k(), n)
            }
            (TaskKind::Download, true) => format!("下载完成 · {n} / {n}"),
        }
    }

    /// 左下角徽标第二行的进度数字：`k / N`。
    pub fn badge_progress_text(&self) -> String {
        format!("{} / {}", self.progress_k(), self.rows.len())
    }

    /// 左下角徽标的完整文字（标题 + 进度，用间隔点连接）；徽标上把两者分成两行画。
    /// 仅测试里用来核对这两行文字的组合，正式构建不保留。
    #[cfg(test)]
    pub fn badge_text(&self) -> String {
        format!("{} · {}", self.title(), self.badge_progress_text())
    }

    /// 底栏左侧速度文字。
    pub fn speed_text(&self, now: f64) -> String {
        format_speed(self.speed.speed_at(now))
    }

    /// 收下一条检查阶段的文件进度事件：同一文件只前进不后退。
    pub fn apply_check_progress(&mut self, event: &FileProgress) -> bool {
        if self.kind != TaskKind::Check || self.finishing {
            return false;
        }
        let Some(row) = self.rows.get_mut(event.index) else {
            return false;
        };
        let fraction = if event.done {
            1.0
        } else {
            event.fraction.clamp(0.0, 1.0)
        };
        if fraction > row.fraction {
            row.fraction = fraction;
        }
        if event.done || fraction >= 1.0 {
            row.done = true;
            row.fraction = 1.0;
        }
        // 活动行 = 第一个还没完成的行；从当前位置往后推，均摊 O(1)
        let n = self.rows.len();
        while self.active + 1 < n && self.rows[self.active].done {
            self.active += 1;
        }
        if self.rows[self.active].done {
            // 全部完成：活动行停在最后一行
            self.active = n.saturating_sub(1);
        }
        true
    }

    /// 更新/下载阶段：开始下载某一行（`filename` 非空时更新这一行显示的名字）。
    pub fn apply_update_file(
        &mut self,
        index: usize,
        filename: &str,
        total_bytes: Option<u64>,
    ) -> bool {
        if !self.is_download_stage() || self.finishing {
            return false;
        }
        if index >= self.rows.len() {
            return false;
        }
        self.speed.begin_file();
        if self.active != index {
            self.scrolled_to = usize::MAX;
        }
        self.active = index;
        if !filename.is_empty() {
            self.rows[index].filename = filename.to_string();
        }
        self.rows[index].total_bytes = total_bytes;
        self.rows[index].failed = false;
        true
    }

    /// 更新/下载阶段：当前行已下载 `bytes` 字节。
    pub fn apply_update_bytes(&mut self, bytes: u64, now: f64) -> bool {
        if !self.is_download_stage() || self.finishing {
            return false;
        }
        let Some(row) = self.rows.get_mut(self.active) else {
            return false;
        };
        row.fraction = match row.total_bytes {
            Some(total) if total > 0 => (bytes as f64 / total as f64).clamp(0.0, 1.0) as f32,
            _ => {
                if row.done {
                    1.0
                } else {
                    0.0
                }
            }
        };
        self.speed.observe(bytes, now);
        true
    }

    /// 更新/下载阶段：某一行结束（成功或失败）。
    pub fn apply_update_done(&mut self, index: usize, ok: bool) -> bool {
        if !self.is_download_stage() || self.finishing {
            return false;
        }
        let Some(row) = self.rows.get_mut(index) else {
            return false;
        };
        row.done = true;
        row.failed = !ok;
        if ok {
            row.fraction = 1.0;
            // 成功更新的模组立即移出下载列表（索引保留，计数照旧按总行数算）。
            row.dismissed = true;
            // 列表内容变短了：让自动滚动重新核对活动行是否还看得见。
            self.scrolled_to = usize::MAX;
        }
        self.speed.end_file();
        if index == self.active {
            self.active = self
                .rows
                .iter()
                .position(|row| !row.done)
                .unwrap_or(self.rows.len().saturating_sub(1));
            self.scrolled_to = usize::MAX;
        }
        true
    }

    /// 后台说全部结束了：进入完成停留。所有成功/未失败的行画满，失败行保持
    /// 已下载的比例并保留警示色。更新/下载阶段所有没失败的行就此移出下载列表
    /// （包括最后一两行没有逐行收到成功事件的情况）；检查阶段一行都不移除。
    pub fn finish(&mut self) {
        if self.finishing {
            return;
        }
        self.finishing = true;
        self.finish_started = None;
        let dismiss_done = self.is_download_stage();
        for row in &mut self.rows {
            if !row.failed {
                row.fraction = 1.0;
                if dismiss_done {
                    row.dismissed = true;
                }
            }
            row.done = true;
        }
        self.active = self.rows.len().saturating_sub(1);
        self.speed.end_file();
    }

    /// 推进计时：第一次绘制时钉住起点；完成停留到期返回 `false`（该收起了）。
    pub fn tick(&mut self, now: f64) -> bool {
        if self.appear_started.is_none() {
            self.appear_started = Some(now);
        }
        if !self.finishing {
            return true;
        }
        let start = *self.finish_started.get_or_insert(now);
        now - start < COMPLETION_HOLD_SECS as f64
    }

    /// 淡入进度对应的不透明度：关动画时直接 1.0。
    pub fn appear_alpha(&self, now: f64, animate: bool) -> f32 {
        if !animate {
            return 1.0;
        }
        let Some(start) = self.appear_started else {
            return 1.0;
        };
        let t = ((now - start) / APPEAR_SECS as f64).clamp(0.0, 1.0) as f32;
        let rest = 1.0 - t;
        1.0 - rest * rest * rest
    }
}

/// 检查/更新/模组下载任务的总控：持有当前视图、代号与取消令牌。
///
/// `App` 只负责把后台消息与界面动作喂进来，再根据返回值更新 `manage::State`
/// 与全局 `busy`。消息带代号（generation）：取消、收起或开新一轮都会让代号
/// 前进，旧线程迟到的消息一律不认。
#[derive(Debug, Default)]
pub struct TaskController {
    view: Option<TaskView>,
    cancel: Option<CancelToken>,
    generation: u64,
}

impl TaskController {
    pub fn view_mut(&mut self) -> Option<&mut TaskView> {
        self.view.as_mut()
    }

    pub fn is_active(&self) -> bool {
        self.view.is_some()
    }

    /// 当前视图的种类（没有任务时为 `None`）。
    pub fn kind(&self) -> Option<TaskKind> {
        self.view.as_ref().map(|view| view.kind())
    }

    /// 当前任务是否还在跑（没有任务或已进入完成停留时为 `false`）。
    pub fn is_running(&self) -> bool {
        self.view.as_ref().is_some_and(|view| view.is_running())
    }

    /// 开一轮新的检查：返回这一轮的代号和交给后台线程的取消令牌。
    pub fn begin_check(&mut self, filenames: Vec<String>) -> (u64, CancelToken) {
        self.generation = self.generation.wrapping_add(1);
        let token = CancelToken::new();
        self.cancel = Some(token.clone());
        self.view = Some(TaskView::check(self.generation, filenames));
        (self.generation, token)
    }

    /// 开一轮新的更新下载：返回这一轮的代号和取消令牌。
    pub fn begin_update(&mut self, files: Vec<TaskFile>) -> (u64, CancelToken) {
        self.generation = self.generation.wrapping_add(1);
        let token = CancelToken::new();
        self.cancel = Some(token.clone());
        self.view = Some(TaskView::update(self.generation, files));
        (self.generation, token)
    }

    /// 开一轮新的「模组下载」：默认最小化在左下角徽标（不闪大窗口）。返回代号与取消令牌。
    pub fn begin_download(&mut self, files: Vec<TaskFile>) -> (u64, CancelToken) {
        self.generation = self.generation.wrapping_add(1);
        let token = CancelToken::new();
        self.cancel = Some(token.clone());
        self.view = Some(TaskView::download(self.generation, files));
        (self.generation, token)
    }

    /// 把新点下载的模组并进正在进行的「模组下载」任务：返回新行的起始序号（`None` 表示不收）。
    ///
    /// 只有当前视图是 `Download` 且还在跑（未进入完成停留）才收；`Check` / `Update` 活跃、
    /// 下载已在完成停留、或没有任务时一律返回 `None`，不改动当前视图。
    /// 追加不改 `minimized` / 展开状态、不重置 `active` / `follow_active`：新行在队列里等待，
    /// 轮到它时由主线程发 `on_update_file` 把活动行推过去。
    pub fn append_download(&mut self, files: Vec<TaskFile>) -> Option<usize> {
        let view = self.view.as_mut()?;
        if view.kind() != TaskKind::Download || !view.is_running() {
            return None;
        }
        let first = view.rows.len();
        for file in files {
            view.rows.push(TaskRow {
                filename: file.filename,
                fraction: 0.0,
                done: false,
                failed: false,
                total_bytes: file.total_bytes,
                dismissed: false,
            });
        }
        Some(first)
    }

    /// 检查阶段的逐文件进度（代号不匹配、种类不匹配一律丢弃）。
    pub fn on_scan_progress(&mut self, generation: u64, event: &FileProgress) {
        if let Some(view) = self.view.as_mut()
            && view.generation() == generation
            && view.kind() == TaskKind::Check
        {
            view.apply_check_progress(event);
        }
    }

    /// 下载阶段（更新下载 / 模组下载）的逐文件事件。返回 `true` 表示这一条被当前视图收下了
    /// （代号匹配、种类是 `Update` / `Download` 且在跑）；取消/过期/种类不符一律 `false`。
    pub fn on_update_file(
        &mut self,
        generation: u64,
        index: usize,
        filename: &str,
        total_bytes: Option<u64>,
    ) -> bool {
        if let Some(view) = self.view.as_mut()
            && view.generation() == generation
            && view.is_download_stage()
        {
            return view.apply_update_file(index, filename, total_bytes);
        }
        false
    }

    pub fn on_update_bytes(&mut self, generation: u64, bytes: u64, now: f64) -> bool {
        if let Some(view) = self.view.as_mut()
            && view.generation() == generation
            && view.is_download_stage()
        {
            return view.apply_update_bytes(bytes, now);
        }
        false
    }

    pub fn on_update_done(&mut self, generation: u64, index: usize, ok: bool) -> bool {
        if let Some(view) = self.view.as_mut()
            && view.generation() == generation
            && view.is_download_stage()
        {
            return view.apply_update_done(index, ok);
        }
        false
    }

    /// 检查结果到了：只有「当前这一轮、还在跑」才收。返回 `true` 时调用方
    /// 应把结果交给 `manage::State::set_updates`；取消过/过期的一律返回 `false`。
    pub fn accept_updates(&mut self, generation: u64) -> bool {
        let accepted = self.view.as_ref().is_some_and(|view| {
            view.generation() == generation
                && view.kind() == TaskKind::Check
                && view.is_running()
        });
        if accepted {
            self.cancel = None;
            self.finish_or_drop();
        }
        accepted
    }

    /// 更新结果到了：只有「当前这一轮、还在跑」才收。返回 `true` 时调用方
    /// 应清 `update_busy`、写完成提示、清空 `updates` 并刷新列表。
    pub fn accept_updated(&mut self, generation: u64) -> bool {
        let accepted = self.view.as_ref().is_some_and(|view| {
            view.generation() == generation
                && view.kind() == TaskKind::Update
                && view.is_running()
        });
        if accepted {
            self.cancel = None;
            self.finish_or_drop();
        }
        accepted
    }

    /// 模组下载全部结束：只有「当前这一轮、还在跑」才收。返回 `true` 时调用方应收尾
    /// （清排队状态、写完成提示）；最小化时徽标直接消失，展开时进入 0.75s 完成停留后关闭。
    pub fn accept_downloaded(&mut self, generation: u64) -> bool {
        let accepted = self.view.as_ref().is_some_and(|view| {
            view.generation() == generation
                && view.kind() == TaskKind::Download
                && view.is_running()
        });
        if accepted {
            self.cancel = None;
            self.finish_or_drop();
        }
        accepted
    }

    /// 后台说完了：没最小化就进入完成停留；最小化时徽标直接消失。
    fn finish_or_drop(&mut self) {
        let drop_now = self.view.as_ref().is_some_and(|view| view.minimized);
        if drop_now {
            self.view = None;
        } else if let Some(view) = self.view.as_mut() {
            view.finish();
        }
    }

    /// 用户点了「取消 / 关闭」：还在跑就置位令牌、收起视图并推进代号；
    /// 完成停留期间只是收起；重复调用安全。
    pub fn cancel(&mut self) -> CancelOutcome {
        let Some(view) = self.view.as_ref() else {
            return CancelOutcome::None;
        };
        let kind = view.kind();
        if view.is_running() {
            if let Some(token) = self.cancel.take() {
                token.cancel();
            }
            self.view = None;
            self.generation = self.generation.wrapping_add(1);
            CancelOutcome::Cancelled(kind)
        } else {
            self.cancel = None;
            self.view = None;
            self.generation = self.generation.wrapping_add(1);
            CancelOutcome::Dismissed
        }
    }

    /// 完成停留结束/结果已收下：收起视图并推进代号，让迟到的消息全部作废。
    pub fn close(&mut self) {
        if self.view.take().is_some() {
            self.cancel = None;
            self.generation = self.generation.wrapping_add(1);
        }
    }
}

/// 画一帧悬浮任务窗口/徽标，并推进计时。
///
/// `nav_width` 是当前左栏（侧边栏）的逻辑宽度：管理页传 `manage::nav_width_now`（178，
/// 入场动画期间 146→178），账户页 178，主界面 146。大窗口不受它影响；最小化徽标的宽度
/// 由它决定，保证徽标始终收在左栏里面，不会探到右侧内容区。
///
/// 返回 `Some(TaskAction::Close)` 表示完成停留已到期（调用方应收起视图）；
/// `Some(TaskAction::Cancel)` 表示点了「取消/关闭」；其余返回 `None`。
pub fn draw(
    ctx: &egui::Context,
    view: &mut TaskView,
    animate: bool,
    nav_width: f32,
) -> Option<TaskAction> {
    let now = ctx.input(|input| input.time);
    if !view.tick(now) {
        return Some(TaskAction::Close);
    }
    if view.is_morphing() {
        if animate {
            return draw_morph(ctx, view, now, nav_width);
        }
        // 过渡途中关掉了界面动画：不等待，直接落到目标形态（缩小时是徽标、放大时是大窗口）。
        if let Some(morph) = view.morph.take() {
            view.minimized = morph.dir == MorphDir::Minimizing;
        }
    }
    if view.minimized {
        draw_badge(ctx, view, animate, now, nav_width);
        None
    } else {
        draw_window(ctx, view, animate, now)
    }
}

/// 大窗口 Area 的 id（静态大窗口与变形过渡共用同一个 Area / 图层，滚动条与列表状态才能连续）。
fn window_area_id() -> egui::Id {
    egui::Id::unique("aicraft-update-task-window")
}

/// 左下角徽标 Area 的 id（静态徽标与预热共用）。
fn badge_area_id() -> egui::Id {
    egui::Id::unique("aicraft-update-task-badge")
}

fn draw_window(
    ctx: &egui::Context,
    view: &mut TaskView,
    animate: bool,
    now: f64,
) -> Option<TaskAction> {
    let content = ctx.content_rect();
    let window = window_rect(content);
    let alpha = view.appear_alpha(now, animate);
    let mut minimize = false;
    let mut cancel = false;

    egui::Area::new(window_area_id())
        .order(egui::Order::Foreground)
        .fixed_pos(window.min)
        .movable(false)
        .fade_in(false)
        .show(ctx, |ui| {
            ui.set_opacity(alpha);
            egui::Frame::NONE
                // 实底：不透出底下的管理页内容（不要换回会跟随壁纸透明度的 theme::card_fill()）。
                .fill(WINDOW_FILL)
                .stroke(egui::Stroke::new(1.0, theme::BORDER))
                .corner_radius(egui::CornerRadius::same(WINDOW_RADIUS))
                // 1px 描边也算在 Frame 的外框里：内边距少 1，外框才正好是
                // window_rect 的尺寸，内容区也正好从 window_rect + WINDOW_PAD 开始。
                .inner_margin(egui::Margin::same((WINDOW_PAD - 1.0) as i8))
                .shadow(WINDOW_SHADOW)
                .show(ui, |ui| {
                    let inner_size = egui::vec2(
                        (window.width() - 2.0 * WINDOW_PAD).max(0.0),
                        (window.height() - 2.0 * WINDOW_PAD).max(0.0),
                    );
                    let (inner, _) = ui.allocate_exact_size(inner_size, egui::Sense::hover());
                    // 顶部细薄荷强调线：嵌在内容左右边距之间，不碰圆角。
                    paint_top_accent(ui.painter(), window);
                    draw_header(ui, view, inner, window, &mut minimize);
                    draw_rows(ui, view, window, animate);
                    draw_footer(ui, view, window, now, &mut cancel);
                });
        });

    if minimize {
        if animate {
            // 不瞬切：从当前大窗口矩形出发，用 MORPH_SECS 把同一张卡片飞到左下角徽标。
            view.morph = Some(Morph {
                dir: MorphDir::Minimizing,
                started: now,
                from: window,
            });
        } else {
            view.minimized = true;
        }
        ctx.request_repaint();
    }
    if cancel {
        Some(TaskAction::Cancel)
    } else {
        None
    }
}

/// 顶部的细强调线：嵌在内容左右边距之间，不碰圆角。
fn paint_top_accent(painter: &egui::Painter, window: egui::Rect) {
    let strip = egui::Rect::from_min_max(
        egui::pos2(window.left() + WINDOW_PAD, window.top() + 1.0),
        egui::pos2(window.right() - WINDOW_PAD, window.top() + 4.0),
    );
    painter.rect_filled(strip, egui::CornerRadius::same(2), theme::accent_fill());
}

/// 排一行不换行的文字（可加粗）。加粗必须走 `into_galley`：`layout_no_wrap` 拿不到粗字形。
fn layout_line(
    ui: &egui::Ui,
    text: &str,
    size: f32,
    strong: bool,
    color: egui::Color32,
) -> std::sync::Arc<egui::Galley> {
    let mut rich = egui::RichText::new(text).size(size).color(color);
    if strong {
        rich = rich.strong();
    }
    egui::WidgetText::from(rich).into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        egui::TextStyle::Body,
    )
}

fn draw_header(
    ui: &egui::Ui,
    view: &TaskView,
    inner: egui::Rect,
    window: egui::Rect,
    minimize: &mut bool,
) {
    let painter = ui.painter();
    let header = egui::Rect::from_min_size(inner.min, egui::vec2(inner.width(), HEADER_H));

    // 左侧：浅薄荷圆角图标块 + 自绘循环更新箭头。
    let tile = header_icon_rect(window);
    painter.rect_filled(tile, egui::CornerRadius::same(ICON_RADIUS), theme::accent_soft());
    paint_sync_glyph(painter, tile.center(), theme::accent_strong());

    // 标题（16.5pt 加粗，正文色）。
    let text_x = tile.right() + 12.0;
    let title = layout_line(ui, view.title(), 16.5, true, theme::TEXT);
    let title_pos = egui::pos2(text_x, header.top() + 0.5);
    let title_bottom = title_pos.y + title.size().y;
    painter.galley(title_pos, title, theme::TEXT);

    // 标题下方的状态胶囊：浅薄荷底 + 圆点（完成后换成对勾）+ accent_strong 文字。
    let status = layout_line(ui, &view.status_text(), 11.5, true, theme::accent_strong());
    let pill_w = PILL_PAD_L + PILL_GLYPH_W + PILL_GLYPH_GAP + status.size().x + PILL_PAD_R;
    let pill_top = (title_bottom + 3.0).min(header.bottom() - PILL_H).max(header.top());
    let pill = egui::Rect::from_min_size(egui::pos2(text_x, pill_top), egui::vec2(pill_w, PILL_H));
    painter.rect_filled(
        pill,
        egui::CornerRadius::same((PILL_H * 0.5).round() as u8),
        theme::accent_soft(),
    );
    let glyph = egui::pos2(pill.left() + PILL_PAD_L + PILL_GLYPH_W * 0.5, pill.center().y);
    if view.is_finishing() {
        paint_check(painter, glyph, 3.0, 1.6, theme::accent_strong());
    } else {
        painter.circle_filled(glyph, 3.0, theme::accent_fill());
    }
    let status_pos = egui::pos2(
        glyph.x + PILL_GLYPH_W * 0.5 + PILL_GLYPH_GAP,
        pill.center().y - status.size().y * 0.5,
    );
    painter.galley(status_pos, status, theme::accent_strong());

    // 右上：自绘最小化图标键（32×32 圆角悬浮底 + 一枚向下的折角箭头），不用字体字符/emoji。
    let button = minimize_button_rect(window);
    let response = ui.interact(
        button,
        ui.scope_id().with("aicraft-update-task-minimize"),
        egui::Sense::click(),
    );
    let hot = theme::hover_t(
        ui.ctx(),
        response.id.with("hover"),
        response.hovered() || response.is_pointer_button_down_on(),
    );
    if hot > 0.0 {
        painter.rect_filled(
            button,
            egui::CornerRadius::same(theme::RADIUS_CONTROL),
            theme::hover_fill(theme::CARD, theme::CARD_HOVER, hot),
        );
    }
    paint_collapse_chevron(
        painter,
        button.center(),
        theme::hover_fill(theme::TEXT_WEAK, theme::TEXT, hot),
    );
    if theme::hand(response).clicked() {
        *minimize = true;
    }
}

/// 右上最小化键里的向下折角箭头（V 形）：两笔等长斜线，左上 → 底部尖端 → 右上，
/// 开口朝上、尖端朝下、左右对称；没有竖杆。收起方向与徽标落在左下角一致。
const COLLAPSE_CHEVRON_HALF_W: f32 = 5.0;
const COLLAPSE_CHEVRON_HALF_H: f32 = 2.8;
const COLLAPSE_CHEVRON_STROKE: f32 = 1.9;

fn paint_collapse_chevron(painter: &egui::Painter, center: egui::Pos2, color: egui::Color32) {
    painter.add(egui::Shape::line(
        vec![
            center + egui::vec2(-COLLAPSE_CHEVRON_HALF_W, -COLLAPSE_CHEVRON_HALF_H),
            center + egui::vec2(0.0, COLLAPSE_CHEVRON_HALF_H),
            center + egui::vec2(COLLAPSE_CHEVRON_HALF_W, -COLLAPSE_CHEVRON_HALF_H),
        ],
        egui::Stroke::new(COLLAPSE_CHEVRON_STROKE, color),
    ));
}

/// 头部图标块里的「循环更新」箭头：一段留缺口的圆弧 + 末端两笔箭头折线。
fn paint_sync_glyph(painter: &egui::Painter, center: egui::Pos2, color: egui::Color32) {
    use std::f32::consts::TAU;
    let radius = 8.2;
    let start = -0.62;
    let sweep = TAU - 1.24;
    let segments = 20usize;
    let point_at = |angle: f32| center + egui::vec2(angle.cos(), angle.sin()) * radius;
    let points: Vec<egui::Pos2> = (0..=segments)
        .map(|i| point_at(start + sweep * i as f32 / segments as f32))
        .collect();
    let stroke = egui::Stroke::new(2.0, color);
    painter.add(egui::Shape::line(points, stroke));
    // 末端箭头：沿切线方向回折两笔。
    let tip_angle = start + sweep;
    let tip = point_at(tip_angle);
    let back = -egui::vec2(-tip_angle.sin(), tip_angle.cos());
    let spread = 0.62_f32;
    for sign in [-1.0_f32, 1.0] {
        let (sin, cos) = (sign * spread).sin_cos();
        let barb = egui::vec2(back.x * cos - back.y * sin, back.x * sin + back.y * cos);
        painter.line_segment([tip, tip + barb * 4.4], stroke);
    }
}

/// 一笔对勾（行内完成圆点、状态胶囊、徽标进度环共用）。
fn paint_check(
    painter: &egui::Painter,
    center: egui::Pos2,
    size: f32,
    width: f32,
    color: egui::Color32,
) {
    painter.add(egui::Shape::line(
        vec![
            center + egui::vec2(-0.95 * size, 0.05 * size),
            center + egui::vec2(-0.28 * size, 0.72 * size),
            center + egui::vec2(0.98 * size, -0.76 * size),
        ],
        egui::Stroke::new(width, color),
    ));
}

/// 列表右侧纵向滚动条轨道的矩形（与 egui 0.37 浮动条的几何一致）。
///
/// egui 画纵向条时以 `inner_rect.right() - bar_outer_margin` 为基准、往左占 `bar_width` 宽，
/// 纵向覆盖整个内容视口。测试 / 默认样式 `bar_outer_margin = 0`：轨道是内容右沿往左一条
/// （`list.right() - 10 .. list.right()`）；主题把 `bar_outer_margin` 外推成负值（`-12`），
/// 轨道就整体落在内容右沿外侧的留白里（`list.right() + 2 .. list.right() + 12`）。
fn scrollbar_track_rect(inner_rect: egui::Rect, scroll: egui::style::ScrollStyle) -> egui::Rect {
    let right = inner_rect.right() - scroll.bar_outer_margin;
    egui::Rect::from_min_max(
        egui::pos2(right - scroll.bar_width, inner_rect.top()),
        egui::pos2(right, inner_rect.bottom()),
    )
}

/// 纯函数：主键按下的起点（`press_origin`，只在按着时是 `Some`）落在滚动条轨道上，
/// 就算用户在操作滚动条（点击轨道跳转，或按住滑块拖动）。
///
/// 悬停不算；按在列表行卡片、标题、底栏「取消」按钮或窗口外都不算。按住期间 `press_origin`
/// 保持按下时的位置不变，所以拖着滚动条滑出轨道也仍算这一次滚动条拖动。
fn is_scrollbar_press(press_origin: Option<egui::Pos2>, track: egui::Rect) -> bool {
    press_origin.is_some_and(|origin| track.contains(origin))
}

/// 用户这一帧是否在任务列表区域（内容视口 + 右侧滚动条轨道）里用滚轮 / 触控板纵向滚动。
///
/// 必须在 `ScrollArea::show` 之前调用：ScrollArea 一旦消费滚轮，就会把 `smooth_scroll_delta` 清零。
/// `ui.rect_contains_pointer` 同时核对指针所在图层就是任务窗口这个 Foreground Area，
/// 指针在底层管理页或任务窗口其它位置（标题、底栏、徽标）上的滚轮一律不算。
fn wheel_scrolled_in_list(ui: &egui::Ui, zone: egui::Rect) -> bool {
    ui.input(|i| i.smooth_scroll_delta.y != 0.0) && ui.rect_contains_pointer(zone)
}

fn draw_rows(ui: &mut egui::Ui, view: &mut TaskView, window: egui::Rect, animate: bool) {
    let list = list_rect(window);
    let active = view.active;
    let running = view.is_running();
    // 更新阶段成功更新的行已移出下载列表（`dismissed`）：跳过不占位、不绘制；
    // 检查阶段没有任何行会被移出，照旧全部列出。活动行若恰好是已移出的行
    // （例如最后一行也成功了、还在等 `finish`），就没有可追的滚动目标。
    let active_listed = view.rows.get(active).is_some_and(|row| !row.dismissed);

    // —— 用户是否接管了滚动 ——
    // 滚轮 / 触控板：必须在 ScrollArea 消费之前读 `smooth_scroll_delta`（消费后会被清零），
    // 只认指针落在列表区域（视口 ∪ 滚动条轨道）里的纵向滚动。
    // 滚动条：主键按下的起点落在右侧轨道上（点击跳转或按住拖动；按住期间起点不变）。
    // 任意一个发生，本任务就停止自动跟随活动行；同一帧里也不再请求 `scroll_to_rect`。
    let track = scrollbar_track_rect(list, ui.spacing().scroll);
    let wheel = wheel_scrolled_in_list(ui, list.union(track));
    let bar_press = ui.input(|i| is_scrollbar_press(i.pointer.press_origin(), track));
    let mut follow = view.follow_active && !wheel && !bar_press;
    let mut scrolled_to = view.scrolled_to;
    let out = ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(list)
            .layout(egui::Layout::top_down(egui::Align::Min)),
        |ui| {
            egui::ScrollArea::vertical()
                .id_salt(("aicraft-update-task-list", view.generation))
                .auto_shrink([false, false])
                .animated(animate)
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = ROW_GAP;
                    let viewport = ui.clip_rect();
                    let mut active_rect = None;
                    let mut active_visible = false;
                    for (index, row) in view.rows.iter().enumerate() {
                        if row.dismissed {
                            continue;
                        }
                        let (row_rect, _) = ui.allocate_exact_size(
                            egui::vec2(ui.available_width(), ROW_H),
                            egui::Sense::hover(),
                        );
                        paint_row(ui, row_rect, row, running && index == active);
                        if index == active {
                            active_rect = Some(row_rect);
                            active_visible = viewport.contains_rect(row_rect);
                        }
                    }
                    if !follow {
                        // 用户已经接管滚动（或本任务此前就停止了跟随）：不请求任何自动滚动，
                        // 也不碰 offset；列表位置完全由 egui 记住的滚动偏移与用户输入决定。
                    } else if !active_listed {
                        // 活动行已移出列表：没有要追的行，记下来即可。
                        scrolled_to = active;
                    } else if active != scrolled_to {
                        if active_visible {
                            // 已经在视野里就不动列表，免得每换一行就跳一下
                            scrolled_to = active;
                        } else if let Some(target) = active_rect {
                            // 没露出来就请求滚过去；滚到位（下一帧可见）之前一直请求，
                            // 这样第一帧 Area 的 sizing pass 把请求吞掉也不会丢。
                            ui.scroll_to_rect(target, Some(egui::Align::Center));
                        }
                    }
                })
        },
    );
    // 同一帧里 egui 自己认出的滚动条交互（按住 / 拖动 / 点按；纵向条是滚动区 id 的 1 号子 id）
    // 也算用户滚动：覆盖滚动条还在淡入、轨道位置与稳态略有偏差的那几帧。只认滚动条这一个
    // 控件的响应，不用全局 `pointer.any_down()`，所以按住标题、行卡片或「取消」不会误伤自动跟随。
    let bar_engaged = out.inner.content_size.y > out.inner.inner_rect.height() + 0.5
        && ui
            .ctx()
            .read_response(out.inner.id.with(1usize))
            .is_some_and(|response| {
                response.is_pointer_button_down_on() || response.dragged() || response.clicked()
            });
    if bar_engaged {
        follow = false;
    }
    view.follow_active = follow;
    view.scrolled_to = scrolled_to;
}

/// 画一张行卡片：浅色圆角底 + 左侧状态圆点/对勾/叉 + 文件名 + 右侧百分比或状态标签 + 细进度条。
fn paint_row(ui: &egui::Ui, rect: egui::Rect, row: &TaskRow, active: bool) {
    let painter = ui.painter();
    // 行卡片底色：失败浅红、完成浅灰蓝、活动浅薄荷、等待浅灰蓝。
    let (surface, stroke, name_color) = if row.failed {
        (
            theme::DANGER_TINT,
            theme::hover_fill(theme::DANGER_TINT, theme::DANGER, 0.30),
            theme::DANGER,
        )
    } else if row.done {
        (theme::CARD_HOVER, theme::RULE, theme::TEXT_WEAK)
    } else if active {
        (
            theme::accent_soft(),
            theme::hover_fill(theme::accent_soft(), theme::accent_fill(), 0.38),
            theme::TEXT,
        )
    } else {
        (theme::CARD_HOVER, theme::RULE, theme::TEXT)
    };
    painter.rect(
        rect,
        egui::CornerRadius::same(theme::RADIUS_CONTROL),
        surface,
        egui::Stroke::new(1.0, stroke),
        egui::StrokeKind::Inside,
    );

    let center_y = rect.top() + ROW_TEXT_CY;
    let glyph = egui::pos2(rect.left() + ROW_PAD_X + ROW_GLYPH_BOX * 0.5, center_y);
    paint_row_glyph(painter, glyph, row, active);

    // 右侧小标签：等待 / 0% / 62% / 完成 / 失败。
    let (label, label_color) = if row.failed {
        ("失败".to_string(), theme::DANGER)
    } else if row.done {
        ("完成".to_string(), theme::TEXT_WEAK)
    } else if row.fraction > 0.0 || active {
        (
            format!("{}%", (row.fraction.clamp(0.0, 1.0) * 100.0).round() as u32),
            theme::accent_strong(),
        )
    } else {
        ("等待".to_string(), theme::TEXT_FAINT)
    };
    let label_galley = painter.layout_no_wrap(
        label,
        egui::FontId::new(11.0, egui::FontFamily::Proportional),
        label_color,
    );
    let label_w = label_galley.size().x;
    let label_pos = egui::pos2(
        rect.right() - ROW_PAD_X - label_w,
        center_y - label_galley.size().y * 0.5,
    );
    painter.galley(label_pos, label_galley, label_color);

    // 文件名：过长用省略号收尾，不撑破行卡片。
    let name_left = glyph.x + ROW_GLYPH_BOX * 0.5 + ROW_GLYPH_GAP;
    let name_max = (label_pos.x - 8.0 - name_left).max(0.0);
    let mut rich = egui::RichText::new(&row.filename).size(12.0).color(name_color);
    if active && !row.done && !row.failed {
        rich = rich.strong();
    }
    let galley = egui::WidgetText::from(rich).into_galley(
        ui,
        Some(egui::TextWrapMode::Truncate),
        name_max,
        egui::TextStyle::Body,
    );
    ui.painter().galley(
        egui::pos2(name_left, center_y - galley.size().y * 0.5),
        galley,
        name_color,
    );

    // 细圆角进度条：轨道 TRACK、填充 accent_fill（失败行 DANGER），宽度按行 fraction。
    let bar = egui::Rect::from_min_size(
        egui::pos2(
            rect.left() + ROW_PAD_X,
            rect.bottom() - ROW_BAR_BOTTOM - BAR_H,
        ),
        egui::vec2((rect.width() - 2.0 * ROW_PAD_X).max(0.0), BAR_H),
    );
    let radius = egui::CornerRadius::same((BAR_H * 0.5) as u8);
    painter.rect_filled(bar, radius, theme::TRACK);
    let fraction = row.fraction.clamp(0.0, 1.0);
    if fraction > 0.0 {
        let fill_rect = egui::Rect::from_min_size(
            bar.min,
            egui::vec2(bar.width() * fraction, bar.height()),
        );
        let fill = if row.failed {
            theme::DANGER
        } else {
            theme::accent_fill()
        };
        painter.rect_filled(fill_rect, radius, fill);
    }
}

/// 行首状态小圆点：完成=浅绿圆底对勾、失败=红底白叉、活动=白底薄荷圆点、等待=空心细环。
fn paint_row_glyph(painter: &egui::Painter, center: egui::Pos2, row: &TaskRow, active: bool) {
    const R: f32 = 7.5;
    if row.failed {
        painter.circle_filled(center, R, theme::DANGER);
        let s = 2.6;
        let stroke = egui::Stroke::new(1.6, theme::CARD);
        painter.line_segment([center + egui::vec2(-s, -s), center + egui::vec2(s, s)], stroke);
        painter.line_segment([center + egui::vec2(-s, s), center + egui::vec2(s, -s)], stroke);
    } else if row.done {
        painter.circle_filled(center, R, theme::accent_soft());
        paint_check(painter, center, 3.4, 1.7, theme::accent_strong());
    } else if active {
        painter.circle_filled(center, R, theme::CARD);
        painter.circle_filled(center, 3.0, theme::accent_fill());
    } else {
        painter.circle_stroke(center, R - 0.5, egui::Stroke::new(1.5, theme::BORDER));
    }
}

fn draw_footer(
    ui: &egui::Ui,
    view: &TaskView,
    window: egui::Rect,
    now: f64,
    cancel: &mut bool,
) {
    let inner = window.shrink(WINDOW_PAD);
    let footer = egui::Rect::from_min_size(
        egui::pos2(inner.left(), inner.bottom() - FOOTER_H),
        egui::vec2(inner.width(), FOOTER_H),
    );
    let painter = ui.painter();

    // 列表与底栏之间一条细 RULE 分隔线。
    painter.hline(
        inner.x_range(),
        footer.top() - FOOTER_GAP * 0.5,
        egui::Stroke::new(1.0, theme::RULE),
    );

    // 左侧速度读数胶囊：只在更新下载 / 模组下载运行中显示（下载小图标 + 「速度」小字 + 数值）。
    // 检查阶段没有下载字节、完成停留时下载已经结束，这两处都不画胶囊、图标与文字，
    // 底栏左侧留空；分隔线与右侧「取消 / 关闭」按钮的位置不变。
    if view.is_download_stage() && !view.is_finishing() {
        let label = layout_line(ui, "速度", 11.0, false, theme::TEXT_WEAK);
        let value = layout_line(ui, &view.speed_text(now), 11.5, true, theme::TEXT);
        let (label_w, value_w) = (label.size().x, value.size().x);
        let capsule_w = SPEED_PAD_L + SPEED_ICON_W + 6.0 + label_w + 8.0 + value_w + SPEED_PAD_R;
        let capsule = egui::Rect::from_min_size(
            egui::pos2(inner.left(), footer.center().y - SPEED_H * 0.5),
            egui::vec2(capsule_w, SPEED_H),
        );
        painter.rect(
            capsule,
            egui::CornerRadius::same((SPEED_H * 0.5) as u8),
            theme::CARD_HOVER,
            egui::Stroke::new(1.0, theme::RULE),
            egui::StrokeKind::Inside,
        );
        paint_speed_glyph(
            painter,
            egui::pos2(
                capsule.left() + SPEED_PAD_L + SPEED_ICON_W * 0.5,
                capsule.center().y,
            ),
        );
        let label_x = capsule.left() + SPEED_PAD_L + SPEED_ICON_W + 6.0;
        painter.galley(
            egui::pos2(label_x, capsule.center().y - label.size().y * 0.5),
            label,
            theme::TEXT_WEAK,
        );
        let value_x = label_x + label_w + 8.0;
        painter.galley(
            egui::pos2(value_x, capsule.center().y - value.size().y * 0.5),
            value,
            theme::TEXT,
        );
    }

    // 右侧按钮：运行中「取消」是白底细边次按钮（悬停转浅薄荷）；完成停留时「关闭」是薄荷实心主按钮。
    let button = cancel_button_rect(window);
    let finishing = view.is_finishing();
    let label = if finishing { "关闭" } else { "取消" };
    if paint_pill_button(ui, button, label, finishing) {
        *cancel = true;
    }
}

/// 速度读数左侧的小下载箭头（落进托盘）。
fn paint_speed_glyph(painter: &egui::Painter, center: egui::Pos2) {
    let stroke = egui::Stroke::new(1.6, theme::accent_strong());
    painter.line_segment([center + egui::vec2(0.0, -4.5), center + egui::vec2(0.0, 1.8)], stroke);
    painter.line_segment([center + egui::vec2(-2.8, -0.8), center + egui::vec2(0.0, 2.0)], stroke);
    painter.line_segment([center + egui::vec2(2.8, -0.8), center + egui::vec2(0.0, 2.0)], stroke);
    painter.line_segment([center + egui::vec2(-4.4, 4.2), center + egui::vec2(4.4, 4.2)], stroke);
}

/// 底栏按钮：与弹窗按钮同一副骨架（34 高、圆角 10、13.5pt），悬停有薄荷色反馈。
/// 次按钮白底细边 → 悬停浅薄荷底 + 薄荷描边 + `accent_strong` 字；
/// 主按钮薄荷实心 → 悬停加深到 `accent_strong`，字色 `accent_ink`。
fn paint_pill_button(ui: &egui::Ui, rect: egui::Rect, label: &str, primary: bool) -> bool {
    let response = ui.interact(
        rect,
        ui.scope_id().with("aicraft-update-task-action"),
        egui::Sense::click(),
    );
    let hot = theme::hover_t(
        ui.ctx(),
        response.id.with("hover"),
        response.hovered() || response.is_pointer_button_down_on(),
    );
    let radius = egui::CornerRadius::same(theme::RADIUS_CONTROL);
    let painter = ui.painter();
    let ink = if primary {
        let fill = theme::hover_fill(theme::accent_fill(), theme::accent_strong(), hot);
        painter.rect_filled(rect, radius, fill);
        theme::accent_ink()
    } else {
        let fill = theme::hover_fill(theme::CARD, theme::accent_soft(), hot);
        let stroke = theme::hover_fill(theme::BORDER, theme::accent_fill(), hot);
        let ink = theme::hover_fill(theme::TEXT, theme::accent_strong(), hot);
        painter.rect(
            rect,
            radius,
            fill,
            egui::Stroke::new(1.0, stroke),
            egui::StrokeKind::Inside,
        );
        ink
    };
    let galley = layout_line(ui, label, 13.5, primary, ink);
    painter.galley(
        egui::pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        ink,
    );
    theme::hand(response).clicked()
}

/// 左下角任务徽标：紧凑两行小卡片（左进度环 + 右标题 / 进度数字 + 细进度条）。
///
/// 宽度由 `badge_rect(content, nav_width)` 按左栏宽度算好（178 → 154、146 → 122），
/// 文字按实际可用宽度排版：正常左栏下标题「模组更新检查」/「模组更新」与「k / N」
/// 完整显示，只有极端窄的左栏才会逐级缩小字号、最后才省略号收尾，绝不溢出徽标。
///
/// 点徽标恢复大窗口：`animate_ui = true` 时从徽标矩形出发播放放大过渡（`MorphDir::Restoring`），
/// 并把 `minimized` 立刻置回 `false`；关动画时直接切回大窗口。
fn draw_badge(ctx: &egui::Context, view: &mut TaskView, animate: bool, now: f64, nav_width: f32) {
    let content = ctx.content_rect();
    let rect = badge_rect(content, nav_width);
    let alpha = view.appear_alpha(now, animate);
    // 先预热大窗口 Area：模组下载一开始就是徽标，大窗口 Area 从未画过；不预热的话点徽标后
    // 放大过渡的第一帧会被 egui 当成 sizing pass 整帧隐藏，卡片起飞的瞬间闪掉一帧。
    warm_window_area(ctx);
    if show_badge_area(ctx, view, rect, alpha) {
        // 点徽标：开动画时从徽标矩形出发播放放大过渡；关动画时直接切回大窗口。
        if animate {
            view.morph = Some(Morph {
                dir: MorphDir::Restoring,
                started: now,
                from: rect,
            });
        }
        view.minimized = false;
        ctx.request_repaint();
    }
}

/// 画一枚可交互的静态徽标，返回是否点了徽标要求恢复大窗口。
fn show_badge_area(ctx: &egui::Context, view: &TaskView, rect: egui::Rect, opacity: f32) -> bool {
    let mut restore = false;
    egui::Area::new(badge_area_id())
        .order(egui::Order::Foreground)
        .fixed_pos(rect.min)
        .movable(false)
        .fade_in(false)
        .show(ctx, |ui| {
            ui.set_opacity(opacity);
            egui::Frame::NONE
                // 实底：徽标叠在壁纸/侧栏上，透底会让文字发糊。
                .fill(WINDOW_FILL)
                .stroke(egui::Stroke::new(1.0, theme::BORDER))
                .corner_radius(egui::CornerRadius::same(BADGE_RADIUS))
                // 把 1px 描边算进去：内容区 = rect 缩 (BADGE_PAD_X + 1, BADGE_PAD_Y + 1)
                .inner_margin(egui::Margin::symmetric(BADGE_PAD_X as i8, BADGE_PAD_Y as i8))
                .shadow(BADGE_SHADOW)
                .show(ui, |ui| {
                    let inner_size = egui::vec2(
                        (rect.width() - 2.0 * (BADGE_PAD_X + 1.0)).max(0.0),
                        (rect.height() - 2.0 * (BADGE_PAD_Y + 1.0)).max(0.0),
                    );
                    let (inner, _) = ui.allocate_exact_size(inner_size, egui::Sense::hover());
                    let response = ui.interact(
                        rect,
                        egui::Id::unique("aicraft-update-task-badge-click"),
                        egui::Sense::click(),
                    );
                    let hot = theme::hover_t(
                        ui.ctx(),
                        response.id.with("hover"),
                        response.hovered() || response.is_pointer_button_down_on(),
                    );
                    if hot > 0.0 {
                        // 悬停反馈：整枚徽标内底在实白与 CARD_HOVER 之间过渡（实色，不透底）。
                        ui.painter().rect_filled(
                            rect.shrink(1.0),
                            egui::CornerRadius::same(BADGE_RADIUS - 1),
                            theme::hover_fill(WINDOW_FILL, theme::CARD_HOVER, hot),
                        );
                    }
                    paint_badge_content(ui, view, inner);
                    if theme::hand(response).clicked() {
                        restore = true;
                    }
                });
        });
    restore
}

/// 徽标的内容：左侧进度环 + 右侧两行（标题 / `k / N`）+ 下方细进度条，全部按 `inner`（描边以内的内容区）布局。
///
/// 静态徽标传徽标的内容区；变形过渡里传**飞行卡片自己**的内容区（`card` 缩 `BADGE_PAD + 1`），
/// 所以内容跟着卡片一起收拢 / 展开，过渡终点正好与静态徽标逐像素一致。
fn paint_badge_content(ui: &egui::Ui, view: &TaskView, inner: egui::Rect) {
    let progress = view.overall_fraction();
    let finishing = view.is_finishing();
    let title_text = view.title();
    let progress_text = view.badge_progress_text();
    // 左侧进度环（半径 10、描边 3）：圆心离内容区左边 11.5 才不越出徽标。
    let ring_half = BADGE_RING_R + 1.5;
    let ring_center = egui::pos2(inner.left() + ring_half, inner.center().y);
    paint_ring(
        ui.painter(),
        ring_center,
        BADGE_RING_R,
        progress,
        theme::accent_fill(),
        theme::TRACK,
        finishing || progress >= 0.999,
    );
    // 右侧两行：标题 + 进度数字「k / N」，下方一条按整体完成度推进的细进度条。
    let text_left = ring_center.x + ring_half + BADGE_RING_GAP;
    let avail = (inner.right() - text_left).max(0.0);
    let title = badge_title_galley(ui, title_text, avail);
    let progress_galley = layout_truncated(
        ui,
        &progress_text,
        BADGE_PROGRESS_SIZE,
        true,
        theme::accent_strong(),
        avail,
    );
    let title_top = inner.top() + 0.5;
    let progress_top = title_top + title.size().y + 2.0;
    let painter = ui.painter();
    painter.galley(egui::pos2(text_left, title_top), title, theme::TEXT);
    painter.galley(
        egui::pos2(text_left, progress_top),
        progress_galley,
        theme::accent_strong(),
    );
    let bar = egui::Rect::from_min_size(
        egui::pos2(text_left, inner.bottom() - 6.0),
        egui::vec2(avail, BADGE_BAR_H),
    );
    let radius = egui::CornerRadius::same(2);
    painter.rect_filled(bar, radius, theme::TRACK);
    if progress > 0.0 {
        let fill = egui::Rect::from_min_size(
            bar.min,
            egui::vec2(bar.width() * progress, bar.height()),
        );
        painter.rect_filled(fill, radius, theme::accent_fill());
    }
}

/// 徽标描边以内的内容区：`rect` 四边各缩进 `BADGE_PAD + 1px 描边`。
fn badge_inner_rect(rect: egui::Rect) -> egui::Rect {
    egui::Rect::from_min_max(
        rect.min + egui::vec2(BADGE_PAD_X + 1.0, BADGE_PAD_Y + 1.0),
        rect.max - egui::vec2(BADGE_PAD_X + 1.0, BADGE_PAD_Y + 1.0),
    )
}

/// 预热左下角徽标 Area：不可交互地登记一次徽标 Area 并占好与静态徽标同尺寸的位置，
/// 让 egui 记住它的尺寸——Area 第一次出现要一帧 sizing pass（整帧不可见），若等到缩到终点
/// 才第一次画静态徽标，中间会闪掉一帧。预热帧什么也不画（只 `allocate_exact_size`），
/// 不注册任何控件；变形过渡期间每帧调用一次即可。
fn warm_badge_area(ctx: &egui::Context, nav_width: f32) {
    let rect = badge_rect(ctx.content_rect(), nav_width);
    egui::Area::new(badge_area_id())
        .order(egui::Order::Foreground)
        .fixed_pos(rect.min)
        .movable(false)
        .fade_in(false)
        .interactable(false)
        .show(ctx, |ui| {
            let _ = ui.allocate_exact_size(rect.size(), egui::Sense::hover());
        });
}

/// 预热大窗口 Area：不可交互地登记一次窗口 Area 并占好与静态大窗口同尺寸的位置，
/// 让 egui 记住它的尺寸。停在徽标形态时每帧调用一次即可（只占位、不画形状、不注册控件，
/// `interactable(false)` 所以点击照常落到徽标或下面的页面上）。
fn warm_window_area(ctx: &egui::Context) {
    let window = window_rect(ctx.content_rect());
    egui::Area::new(window_area_id())
        .order(egui::Order::Foreground)
        .fixed_pos(window.min)
        .movable(false)
        .fade_in(false)
        .interactable(false)
        .show(ctx, |ui| {
            // 与静态大窗口 `Frame` 的外框同尺寸（520×390），Area 记住的尺寸才和真窗口一致。
            let _ = ui.allocate_exact_size(window.size(), egui::Sense::hover());
        });
}

/// 画一帧「大窗口 ⇄ 左下角徽标」的变形过渡（只在 `animate_ui = true` 且 `view.morph` 为 `Some` 时调用）。
///
/// 画面是**同一张**实底卡片（`WINDOW_FILL`，alpha 255）在两端之间飞行，不是两张图交叉淡入淡出：
/// 1. 卡片：矩形按 [`lerp_rect`] 从起点插值到目标（缩小时目标 = 当前左栏下的徽标 rect，
///    放大时 = 大窗口 rect），圆角 16 → 14、投影从窗口的深投影渐变到徽标的轻投影；
///    卡片始终画在窗口那个 Foreground Area（[`window_area_id`]）里，置顶于管理页之上。
/// 2. 大窗口内容（强调线、标题、状态胶囊、列表、底栏）：按大窗口原布局画，裁切到飞行卡片内，
///    缩小时开头 30% 淡出、放大时后 50% 淡入；列表的 ScrollArea 与静态大窗口同一条 id 链，
///    滚动位置 / 自动跟随状态跨过渡保持。
/// 3. 徽标内容（进度环、两行文字、细条）：按**飞行卡片自己**的矩形布局（[`paint_badge_content`]），
///    跟着卡片一起收拢 / 展开；缩小时后 50% 淡入、放大时开头 30% 淡出。
///
/// 飞行期间内容 ui 全部 `disable()`：取消 / 最小化 / 徽标点击 / 列表滚动都不响应，
/// 不显示悬停态；徽标 Area 只做透明预热（不注册点击）。进度到达 1 时落到静态形态并返回
/// 静态绘制结果（这一帧直接画静态徽标 / 静态大窗口，不出现空白帧）。
fn draw_morph(
    ctx: &egui::Context,
    view: &mut TaskView,
    now: f64,
    nav_width: f32,
) -> Option<TaskAction> {
    let morph = view.morph?;
    let content = ctx.content_rect();
    let target = morph.target(content, nav_width);
    let p = morph.progress(now);
    if p >= 1.0 {
        // 过渡走完：落到静态形态。这一帧直接按终态画，卡片与静态徽标 / 大窗口严丝合缝。
        view.morph = None;
        view.minimized = morph.dir == MorphDir::Minimizing;
        return if view.minimized {
            draw_badge(ctx, view, true, now, nav_width);
            None
        } else {
            draw_window(ctx, view, true, now)
        };
    }

    let appear = view.appear_alpha(now, true);
    let eased = morph_ease(p);
    let card = lerp_rect(morph.from, target, eased);
    let radius = lerp_radius(WINDOW_RADIUS, BADGE_RADIUS, eased);
    let shadow = lerp_shadow(WINDOW_SHADOW, BADGE_SHADOW, eased);
    let (window_alpha, badge_alpha) = match morph.dir {
        MorphDir::Minimizing => (morph_fade_out(p), morph_fade_in(p)),
        MorphDir::Restoring => (morph_fade_in(p), morph_fade_out(p)),
    };
    let window = window_rect(content);
    let window_inner = window.shrink(WINDOW_PAD);

    // 先把徽标 Area 预热一遍：缩到终点切到静态徽标时第一帧就能出图形，不闪一帧。
    warm_badge_area(ctx, nav_width);

    egui::Area::new(window_area_id())
        .order(egui::Order::Foreground)
        .fixed_pos(card.min)
        .movable(false)
        .fade_in(false)
        // 飞行卡片所在的图层保持可交互（挡住底下管理页的悬停 / 点击，指针不会“穿透”到背景按钮），
        // 但 Area 自身只感知悬停：点卡片不会把这一层提到最上面，也不会有任何点击 / 拖拽行为。
        .sense(egui::Sense::hover())
        // 卡片始终在内容区内（两端都在、插值在凸包内），不需要约束；也避免上一帧尺寸影响定位。
        .constrain(false)
        .show(ctx, |ui| {
            let _ = ui.allocate_rect(card, egui::Sense::hover());
            // 1) 卡片：投影 + 实底 + 1px 描边。填充固定 WINDOW_FILL（alpha 255），不透出底下的管理页。
            //    乘上出现淡入的不透明度（正常操作时早已是 1.0；只有窗口刚出现的 0.14s 内点箭头才 < 1）。
            let mut painter = ui.painter().clone();
            painter.multiply_opacity(appear);
            painter.add(shadow.as_shape(card, radius));
            painter.rect(
                card,
                radius,
                WINDOW_FILL,
                egui::Stroke::new(1.0, theme::BORDER),
                egui::StrokeKind::Inside,
            );

            // 2) 大窗口内容：按大窗口原布局画，裁切到飞行卡片内（文字、进度条不会溢到卡片外）。
            //    内容 ui 不指定 id_salt → 与静态大窗口里 Frame::begin 创建的内容 ui 同一条
            //    id 链（"child"），列表 ScrollArea 的 id 在过渡前后一致，滚动位置不会丢。
            if window_alpha > 0.001 {
                let mut win_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(window_inner)
                        .layout(egui::Layout::top_down(egui::Align::Min)),
                );
                win_ui.set_clip_rect(card.intersect(win_ui.clip_rect()));
                win_ui.set_opacity(appear * window_alpha);
                win_ui.disable();
                let mut no_minimize = false;
                let mut no_cancel = false;
                paint_top_accent(win_ui.painter(), window);
                draw_header(&win_ui, view, window_inner, window, &mut no_minimize);
                draw_rows(&mut win_ui, view, window, true);
                draw_footer(&win_ui, view, window, now, &mut no_cancel);
            }

            // 3) 徽标内容：画在飞行卡片自己的矩形里（跟着卡片一起收拢 / 展开），同样裁切到卡片内。
            if badge_alpha > 0.001 {
                let inner = badge_inner_rect(card);
                let mut badge_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .id_salt("aicraft-update-task-morph-badge")
                        .max_rect(inner)
                        .layout(egui::Layout::top_down(egui::Align::Min)),
                );
                badge_ui.set_clip_rect(card.intersect(badge_ui.clip_rect()));
                badge_ui.set_opacity(appear * badge_alpha);
                badge_ui.disable();
                paint_badge_content(&badge_ui, view, inner);
            }
        });
    // 过渡期间每帧都要重画，直到进度走完。
    ctx.request_repaint();
    None
}

/// 徽标里的单行文字：超出可用宽度用省略号收尾，保证不越出徽标。
fn layout_truncated(
    ui: &egui::Ui,
    text: &str,
    size: f32,
    strong: bool,
    color: egui::Color32,
    max_width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut rich = egui::RichText::new(text).size(size).color(color);
    if strong {
        rich = rich.strong();
    }
    egui::WidgetText::from(rich).into_galley(
        ui,
        Some(egui::TextWrapMode::Truncate),
        max_width.max(0.0),
        egui::TextStyle::Body,
    )
}

/// 徽标标题：先按 11pt 排；只有极窄时才逐级降到 10.5 / 10pt，仍放不下才省略号收尾。
/// 178 / 146 左栏下可用宽 102 / 70，「模组更新检查」（6 个汉字 ≈ 66）都能完整显示。
fn badge_title_galley(
    ui: &egui::Ui,
    title: &str,
    max_width: f32,
) -> std::sync::Arc<egui::Galley> {
    for size in [BADGE_TITLE_SIZE, 10.5, 10.0] {
        let galley = layout_truncated(ui, title, size, true, theme::TEXT, max_width);
        if !galley.elided {
            return galley;
        }
    }
    layout_truncated(ui, title, 10.0, true, theme::TEXT, max_width)
}

fn paint_ring(
    painter: &egui::Painter,
    center: egui::Pos2,
    radius: f32,
    fraction: f32,
    color: egui::Color32,
    track: egui::Color32,
    check: bool,
) {
    painter.circle_stroke(center, radius, egui::Stroke::new(3.0, track));
    if check || fraction >= 0.999 {
        painter.circle_filled(center, radius, theme::accent_soft());
        paint_check(painter, center, 3.9, 1.8, theme::accent_strong());
    } else if fraction > 0.0 {
        let start = -std::f32::consts::FRAC_PI_2;
        let sweep = std::f32::consts::TAU * fraction.clamp(0.0, 1.0);
        let segments = ((sweep / 0.18).ceil() as usize).max(2);
        let points: Vec<egui::Pos2> = (0..=segments)
            .map(|i| {
                let angle = start + sweep * i as f32 / segments as f32;
                center + egui::vec2(angle.cos(), angle.sin()) * radius
            })
            .collect();
        painter.add(egui::Shape::line(
            points,
            egui::Stroke::new(3.0, color),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(w: f32, h: f32) -> egui::Rect {
        egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h))
    }

    fn walk(shape: &egui::epaint::Shape, visit: &mut impl FnMut(&egui::epaint::Shape)) {
        match shape {
            egui::epaint::Shape::Vec(v) => {
                for s in v {
                    walk(s, visit);
                }
            }
            other => visit(other),
        }
    }

    fn find_text(shapes: &[egui::epaint::ClippedShape], needle: &str) -> Vec<egui::Rect> {
        let mut found = Vec::new();
        for cs in shapes {
            walk(&cs.shape, &mut |s| {
                if let egui::epaint::Shape::Text(t) = s
                    && t.galley.text().contains(needle)
                {
                    found.push(egui::Rect::from_min_size(t.pos, t.galley.size()));
                }
            });
        }
        found
    }

    /// 整段文字完全相等（不是包含）的文本矩形。
    fn find_exact(shapes: &[egui::epaint::ClippedShape], needle: &str) -> Vec<egui::Rect> {
        texts(shapes)
            .into_iter()
            .filter(|(text, _)| text == needle)
            .map(|(_, rect)| rect)
            .collect()
    }

    /// 所有文字：内容、矩形、回退色（我们绘制时传入的文字色）。
    fn text_shapes(
        shapes: &[egui::epaint::ClippedShape],
    ) -> Vec<(String, egui::Rect, egui::Color32)> {
        let mut found = Vec::new();
        for cs in shapes {
            walk(&cs.shape, &mut |s| {
                if let egui::epaint::Shape::Text(t) = s {
                    found.push((
                        t.galley.text().to_string(),
                        egui::Rect::from_min_size(t.pos, t.galley.size()),
                        t.fallback_color,
                    ));
                }
            });
        }
        found
    }

    fn circle_shapes(shapes: &[egui::epaint::ClippedShape]) -> Vec<egui::epaint::CircleShape> {
        let mut found = Vec::new();
        for cs in shapes {
            walk(&cs.shape, &mut |s| {
                if let egui::epaint::Shape::Circle(c) = s {
                    found.push(*c);
                }
            });
        }
        found
    }

    /// 行卡片：宽 `width`、高 `ROW_H` 的矩形，按从上到下排好。
    fn row_cards(
        shapes: &[egui::epaint::ClippedShape],
        width: f32,
    ) -> Vec<egui::epaint::RectShape> {
        let mut found: Vec<egui::epaint::RectShape> = rect_shapes(shapes)
            .into_iter()
            .filter(|r| {
                // egui 的 ScrollArea 在列表内容变短后会在裁剪区里留一枚全透明的占位矩形
                // （fill 与描边都透明、圆角 0），它什么都不画，不算行卡片。
                !(r.fill == egui::Color32::TRANSPARENT && r.stroke.width == 0.0)
                    && (r.rect.width() - width).abs() < 0.75
                    && (r.rect.height() - ROW_H).abs() < 0.01
            })
            .collect();
        found.sort_by(|a, b| a.rect.top().partial_cmp(&b.rect.top()).unwrap());
        found
    }

    /// 五行卡片加起来的高度（含行距）：列表视口应比它矮，第五行起要滚动。
    fn five_rows() -> f32 {
        5.0 * ROW_H + 4.0 * ROW_GAP
    }

    /// 指定颜色、指定折点数的折线路径条数（对勾 3 点、圆弧 21 点、箭头/图标短线 2 点）。
    fn count_paths(shapes: &[egui::epaint::ClippedShape], color: egui::Color32, points: usize) -> usize {
        let mut count = 0;
        for cs in shapes {
            walk(&cs.shape, &mut |s| {
                match s {
                    egui::epaint::Shape::Path(p)
                        if p.points.len() == points
                            && matches!(p.stroke.color, egui::epaint::ColorMode::Solid(c) if c == color) =>
                    {
                        count += 1;
                    }
                    egui::epaint::Shape::LineSegment { stroke, .. }
                        if points == 2 && stroke.color == color =>
                    {
                        count += 1;
                    }
                    _ => {}
                }
            });
        }
        count
    }

    /// 指定颜色、指定折点数的折线路径（返回整条路径，便于核对顶点与线宽）。
    fn paths(
        shapes: &[egui::epaint::ClippedShape],
        color: egui::Color32,
        points: usize,
    ) -> Vec<egui::epaint::PathShape> {
        let mut found = Vec::new();
        for cs in shapes {
            walk(&cs.shape, &mut |s| {
                if let egui::epaint::Shape::Path(p) = s
                    && p.points.len() == points
                    && matches!(p.stroke.color, egui::epaint::ColorMode::Solid(c) if c == color)
                {
                    found.push(p.clone());
                }
            });
        }
        found
    }

    /// 断言右上最小化键里画了一枚向下折角箭头（V 形：左上 → 底部尖端 → 右上，开口朝上），
    /// 并且旧的横线「—」不再出现；返回它的三个折点。
    fn collapse_chevron(
        shapes: &[egui::epaint::ClippedShape],
        window: egui::Rect,
        color: egui::Color32,
    ) -> Vec<egui::Pos2> {
        let min_btn = minimize_button_rect(window);
        let center = min_btn.center();
        let found = paths(shapes, color, 3);
        assert_eq!(found.len(), 1, "最小化键里应有且只有一枚 {color:?} 的向下折角箭头：{found:?}");
        let path = &found[0];
        assert!(!path.closed, "折角箭头应是开口的两笔斜线，不是封闭三角形");
        assert_eq!(path.points.len(), 3, "折角箭头应是三折点折线（左上 → 尖端 → 右上）");
        assert!(
            (path.stroke.width - COLLAPSE_CHEVRON_STROKE).abs() < 0.01,
            "箭头线宽应为 {}，实际 {}",
            COLLAPSE_CHEVRON_STROKE,
            path.stroke.width
        );
        let (left, tip, right) = (path.points[0], path.points[1], path.points[2]);
        assert!(left.x < tip.x && tip.x < right.x, "折点顺序应为左上 → 尖端 → 右上：{:?}", path.points);
        assert!((left.y - right.y).abs() < 0.01, "左右两端点应在同一高度（开口朝上）：{left:?} / {right:?}");
        assert!((tip.x - center.x).abs() < 0.01, "尖端应落在按钮中心线上：{tip:?} vs {center:?}");
        assert!(
            (left.y - (center.y - COLLAPSE_CHEVRON_HALF_H)).abs() < 0.01,
            "两端点应在中心上方 {}：{left:?} vs {center:?}",
            COLLAPSE_CHEVRON_HALF_H
        );
        assert!(
            (tip.y - (center.y + COLLAPSE_CHEVRON_HALF_H)).abs() < 0.01,
            "尖端应在中心下方 {}：{tip:?} vs {center:?}",
            COLLAPSE_CHEVRON_HALF_H
        );
        assert!(tip.y > left.y + 4.0, "尖端应明显低于两端（向下的箭头）：{tip:?} vs {left:?}");
        assert!(
            (right.x - left.x - 2.0 * COLLAPSE_CHEVRON_HALF_W).abs() < 0.01,
            "箭头宽应为 {}：{left:?} / {right:?}",
            2.0 * COLLAPSE_CHEVRON_HALF_W
        );
        assert!(((left.x + right.x) * 0.5 - center.x).abs() < 0.01, "左右端点应关于中心线对称");
        let first = (tip - left).length();
        let second = (right - tip).length();
        assert!((first - second).abs() < 0.01, "两笔斜线应等长：{first} vs {second}");
        assert!(
            min_btn.contains_rect(egui::Rect::from_points(&path.points)),
            "箭头应完整落在 32×32 热区里：{:?}",
            path.points
        );
        assert!(
            rect_shapes(shapes).iter().all(|r| {
                !((r.rect.center() - center).length() < 0.6
                    && (r.rect.width() - 12.0).abs() < 0.01
                    && (r.rect.height() - 2.0).abs() < 0.01)
            }),
            "旧的横线「—」图标不该再画"
        );
        path.points.clone()
    }

    /// 是否有一条指定颜色、横跨 [x0, x1]、位于 y 的水平细线（`painter.hline` 画成分隔线）。
    fn has_hline(
        shapes: &[egui::epaint::ClippedShape],
        color: egui::Color32,
        y: f32,
        x0: f32,
        x1: f32,
    ) -> bool {
        let mut hit = false;
        for cs in shapes {
            walk(&cs.shape, &mut |s| {
                if let egui::epaint::Shape::LineSegment { points, stroke } = s
                    && stroke.color == color
                    && (points[0].y - y).abs() < 0.6
                    && (points[1].y - y).abs() < 0.6
                    && (points[0].x - x0).abs() < 0.6
                    && (points[1].x - x1).abs() < 0.6
                {
                    hit = true;
                }
            });
        }
        hit
    }

    fn texts(shapes: &[egui::epaint::ClippedShape]) -> Vec<(String, egui::Rect)> {
        let mut found = Vec::new();
        for cs in shapes {
            walk(&cs.shape, &mut |s| {
                if let egui::epaint::Shape::Text(t) = s {
                    found.push((
                        t.galley.text().to_string(),
                        egui::Rect::from_min_size(t.pos, t.galley.size()),
                    ));
                }
            });
        }
        found
    }

    /// 带「是否被省略号截断」标记的文字列表。
    fn text_galleys(shapes: &[egui::epaint::ClippedShape]) -> Vec<(String, egui::Rect, bool)> {
        let mut found = Vec::new();
        for cs in shapes {
            walk(&cs.shape, &mut |s| {
                if let egui::epaint::Shape::Text(t) = s {
                    found.push((
                        t.galley.text().to_string(),
                        egui::Rect::from_min_size(t.pos, t.galley.size()),
                        t.galley.elided,
                    ));
                }
            });
        }
        found
    }

    fn rect_shapes(shapes: &[egui::epaint::ClippedShape]) -> Vec<egui::epaint::RectShape> {
        let mut found = Vec::new();
        for cs in shapes {
            walk(&cs.shape, &mut |s| {
                if let egui::epaint::Shape::Rect(r) = s {
                    found.push(r.clone());
                }
            });
        }
        found
    }

    /// 找出所有细进度条矩形（指定填充色），按从上到下排好。
    fn bars(shapes: &[egui::epaint::ClippedShape], fill: egui::Color32) -> Vec<egui::Rect> {
        bars_h(shapes, fill, BAR_H)
    }

    fn bars_h(
        shapes: &[egui::epaint::ClippedShape],
        fill: egui::Color32,
        height: f32,
    ) -> Vec<egui::Rect> {
        let mut found: Vec<egui::Rect> = rect_shapes(shapes)
            .into_iter()
            .filter(|r| r.fill == fill && (r.rect.height() - height).abs() < 0.01)
            .map(|r| r.rect)
            .collect();
        found.sort_by(|a, b| a.top().partial_cmp(&b.top()).unwrap());
        found
    }

    fn find_card(
        shapes: &[egui::epaint::ClippedShape],
        width: f32,
        height: f32,
    ) -> Option<egui::Rect> {
        find_card_shape(shapes, width, height).map(|r| r.rect)
    }

    /// 窗口/徽标的底框矩形（带填充色与描边，便于断言实心不透明）。
    fn find_card_shape(
        shapes: &[egui::epaint::ClippedShape],
        width: f32,
        height: f32,
    ) -> Option<egui::epaint::RectShape> {
        rect_shapes(shapes)
            .into_iter()
            .find(|r| {
                r.fill == WINDOW_FILL
                    && r.stroke.color == theme::BORDER
                    && (r.rect.width() - width).abs() < 1.0
                    && (r.rect.height() - height).abs() < 1.0
            })
    }

    fn press(pos: egui::Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    /// 一帧「指针在 `pos` 上滚轮滚动 `lines` 行」的输入。负数向下滚（看后面的行），正数向上滚。
    fn wheel_event(pos: egui::Pos2, lines: f32) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: egui::vec2(0.0, lines),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            },
        ]
    }

    /// 当前完整落在列表视口 `list` 里的行（按行号升序）。`names` 是每一行画出来的文件名。
    fn visible_rows(
        shapes: &[egui::epaint::ClippedShape],
        list: egui::Rect,
        names: &[String],
    ) -> Vec<usize> {
        names
            .iter()
            .enumerate()
            .filter(|(_, name)| {
                let rects = find_exact(shapes, name);
                rects.len() == 1 && list.contains_rect(rects[0])
            })
            .map(|(index, _)| index)
            .collect()
    }

    /// 变形帧里的飞行卡片：填充 `WINDOW_FILL` + 1px `BORDER` 描边、面积最大的那张圆角矩形。
    ///
    /// 底栏「取消」按钮也是白底 `BORDER` 边，但只有 88×34，面积远小于卡片；窗口内容淡出时
    /// 按钮的底色会被透明度乘掉、不再等于 `WINDOW_FILL`，也不会被误认。
    fn morph_card(shapes: &[egui::epaint::ClippedShape]) -> Option<egui::epaint::RectShape> {
        rect_shapes(shapes)
            .into_iter()
            .filter(|r| {
                r.fill == WINDOW_FILL
                    && r.stroke.color == theme::BORDER
                    && (r.stroke.width - 1.0).abs() < 0.01
            })
            .max_by(|a, b| {
                let area = |r: &egui::epaint::RectShape| r.rect.width() * r.rect.height();
                area(a).partial_cmp(&area(b)).unwrap_or(std::cmp::Ordering::Equal)
            })
    }

    /// 某段文字这一帧实际画出来的不透明度（字形顶点 alpha 的最大值，0–255）：
    /// 淡入 / 淡出中严格介于 0 与 255 之间。没画出来返回 `None`。
    fn text_alpha(shapes: &[egui::epaint::ClippedShape], needle: &str) -> Option<u8> {
        let mut found: Option<u8> = None;
        for cs in shapes {
            walk(&cs.shape, &mut |s| {
                if let egui::epaint::Shape::Text(t) = s
                    && t.galley.text() == needle
                {
                    let vertex = t
                        .galley
                        .rows
                        .iter()
                        .flat_map(|row| row.row.visuals.mesh.vertices.iter())
                        .map(|v| v.color.a())
                        .max()
                        .unwrap_or(0);
                    let a = vertex.max(t.fallback_color.a());
                    found = Some(found.map_or(a, |f| f.max(a)));
                }
            });
        }
        found
    }

    /// 这一帧里的投影（带模糊的矩形）的模糊半径列表，按从大到小排。
    fn shadow_blurs(shapes: &[egui::epaint::ClippedShape]) -> Vec<f32> {
        let mut blurs: Vec<f32> = rect_shapes(shapes)
            .into_iter()
            .filter(|r| r.blur_width > 0.0)
            .map(|r| r.blur_width)
            .collect();
        blurs.sort_by(|a, b| b.partial_cmp(a).unwrap());
        blurs
    }

    /// 过渡帧里所有内容形状都必须被裁到飞行卡片之内：除了卡片本身与它的投影（裁剪区 = 整屏），
    /// 其余形状的裁剪矩形都应落在 `card` 内（不留任何能溢到卡片外的文字 / 进度条）。
    fn assert_content_clipped_to(shapes: &[egui::epaint::ClippedShape], card: egui::Rect, screen: egui::Rect) {
        let mut clipped = 0usize;
        for cs in shapes {
            if matches!(cs.shape, egui::epaint::Shape::Noop) {
                continue;
            }
            let full = (cs.clip_rect.width() - screen.width()).abs() < 0.5
                && (cs.clip_rect.height() - screen.height()).abs() < 0.5;
            if !full {
                clipped += 1;
                assert!(
                    card.expand(0.75).contains_rect(cs.clip_rect),
                    "有形状的裁剪区 {:?} 超出了飞行卡片 {card:?}",
                    cs.clip_rect
                );
            }
        }
        assert!(clipped > 0, "过渡帧里应有被裁到卡片内的内容形状");
    }

    fn check_event(index: usize, fraction: f32, done: bool) -> FileProgress {
        FileProgress {
            index,
            stage: if done {
                aicraft_core::modupdate::ScanStage::Done
            } else {
                aicraft_core::modupdate::ScanStage::Hashing
            },
            fraction,
            done,
        }
    }

    struct Harness {
        ctx: egui::Context,
        screen: egui::Rect,
        now: f64,
        /// 当前左栏（侧边栏）逻辑宽度：默认按管理页 178 算。
        nav_width: f32,
    }

    impl Harness {
        fn new() -> Self {
            let ctx = egui::Context::default();
            crate::install_fonts(&ctx);
            Self {
                ctx,
                screen: screen(900.0, 620.0),
                now: 10.0,
                nav_width: 178.0,
            }
        }

        fn frame(
            &mut self,
            view: &mut TaskView,
            animate: bool,
            events: Vec<egui::Event>,
        ) -> (Option<TaskAction>, egui::FullOutput) {
            let ctx = self.ctx.clone();
            let mut action = None;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(self.screen),
                    time: Some(self.now),
                    events,
                    ..Default::default()
                },
                |_ui| {
                    action = draw(&ctx, view, animate, self.nav_width);
                },
            );
            out.textures_delta.clear();
            (action, out)
        }

        /// 前两帧给 Area 做 sizing pass，返回第二帧（真正出图形的那一帧）。
        fn warm(&mut self, view: &mut TaskView, animate: bool) -> egui::FullOutput {
            let _ = self.frame(view, animate, vec![]);
            self.frame(view, animate, vec![]).1
        }

        fn click(
            &mut self,
            view: &mut TaskView,
            animate: bool,
            pos: egui::Pos2,
        ) -> Option<TaskAction> {
            let _ = self.frame(view, animate, vec![]);
            let _ = self.frame(view, animate, vec![]);
            let _ = self.frame(view, animate, vec![egui::Event::PointerMoved(pos)]);
            let _ = self.frame(view, animate, vec![press(pos, true)]);
            self.frame(view, animate, vec![press(pos, false)]).0
        }

        /// 在 `pos` 处用滚轮滚 `lines` 行（负数向下滚、看后面的行；正数向上滚）：先移动指针，
        /// 再逐帧发 `Event::MouseWheel` 并推进时间，最后不再发滚轮事件、让 egui 把平滑滚动的余量走完。
        /// 返回余量走完后的那一帧输出。
        fn wheel(
            &mut self,
            view: &mut TaskView,
            animate: bool,
            pos: egui::Pos2,
            lines: f32,
            frames: usize,
        ) -> egui::FullOutput {
            let _ = self.frame(view, animate, vec![egui::Event::PointerMoved(pos)]);
            let _ = self.frame(view, animate, vec![egui::Event::PointerMoved(pos)]);
            let mut out = self.frame(view, animate, vec![egui::Event::PointerMoved(pos)]).1;
            for _ in 0..frames {
                self.now += 1.0 / 60.0;
                out = self.frame(view, animate, wheel_event(pos, lines)).1;
            }
            for _ in 0..40 {
                self.now += 1.0 / 60.0;
                out = self.frame(view, animate, vec![egui::Event::PointerMoved(pos)]).1;
            }
            out
        }

        /// 推进一帧时间并发出「指针在 `pos` 处按下 / 松开主键」的事件（用于按住行卡片、拖动滚动条）。
        fn pointer_button(
            &mut self,
            view: &mut TaskView,
            animate: bool,
            pos: egui::Pos2,
            down: bool,
        ) -> egui::FullOutput {
            self.now += 1.0 / 60.0;
            self.frame(view, animate, vec![egui::Event::PointerMoved(pos), press(pos, down)]).1
        }

        /// 推进一帧时间并只移动指针（不按也不松主键：按住拖动时中间那些帧就是这样）。
        fn move_pointer(
            &mut self,
            view: &mut TaskView,
            animate: bool,
            pos: egui::Pos2,
        ) -> egui::FullOutput {
            self.now += 1.0 / 60.0;
            self.frame(view, animate, vec![egui::Event::PointerMoved(pos)]).1
        }

        /// 推进 `frames` 帧（每帧 1/60s、没有输入），用于让悬停 / 滚动条淡入等 egui 动画走完。
        fn idle(&mut self, view: &mut TaskView, animate: bool, frames: usize) -> egui::FullOutput {
            let mut out = self.frame(view, animate, vec![]).1;
            for _ in 0..frames {
                self.now += 1.0 / 60.0;
                out = self.frame(view, animate, vec![]).1;
            }
            out
        }
    }

    #[test]
    fn window_is_centered_and_never_overflows_the_launcher() {
        let content = screen(900.0, 620.0);
        let rect = window_rect(content);
        assert_eq!(rect.width(), WINDOW_W);
        assert_eq!(rect.height(), WINDOW_H);
        assert!((WINDOW_W - 520.0).abs() < 0.01 && (WINDOW_H - 390.0).abs() < 0.01);
        assert!((rect.center().x - content.center().x).abs() < 0.01, "应水平居中");
        assert!((rect.center().y - content.center().y).abs() < 0.01, "应垂直居中");
        assert!(content.contains_rect(rect), "900×620 下窗口 {rect:?} 不该溢出");
        // 列表正好容得下四整行卡片（52×4 + 8×3 = 232），第五行起要滚动查看。
        let list = list_rect(rect);
        assert!((list.height() - 240.0).abs() < 0.01, "列表高度应为 240：{list:?}");
        let four_rows = 4.0 * ROW_H + 3.0 * ROW_GAP;
        assert!(list.height() >= four_rows && list.height() < five_rows(), "一屏应显示四整行：{list:?}");
        let min_btn = minimize_button_rect(rect);
        assert!(rect.contains_rect(min_btn), "最小化键应在窗口内");
        assert!((min_btn.width() - 32.0).abs() < 0.01 && (min_btn.height() - 32.0).abs() < 0.01);
        let cancel_btn = cancel_button_rect(rect);
        assert!(rect.contains_rect(cancel_btn), "取消按钮应在窗口内");
        assert!((cancel_btn.height() - theme::DIALOG_BUTTON_HEIGHT).abs() < 0.01, "按钮应与弹窗按钮同高");
        let tile = header_icon_rect(rect);
        assert!(rect.contains_rect(tile) && (tile.width() - 42.0).abs() < 0.01);

        // 比窗口还小的启动器窗口：夹到内容区内并留边距
        for (w, h) in [(420.0, 260.0), (200.0, 150.0), (1100.0, 760.0)] {
            let content = screen(w, h);
            let rect = window_rect(content);
            assert!(content.contains_rect(rect), "{w}×{h} 下窗口 {rect:?} 溢出 {content:?}");
            assert!(rect.width() <= content.width() - 2.0 * CONTENT_MARGIN + 0.01);
            assert!(rect.height() <= content.height() - 2.0 * CONTENT_MARGIN + 0.01);
        }

        // 徽标贴左栏左下角、宽度自适应左栏：管理页 178 → 154，主界面 146 → 122，绝不越过左栏。
        let manage = badge_rect(content, 178.0);
        assert!(content.contains_rect(manage));
        assert!((manage.left() - BADGE_MARGIN).abs() < 0.01);
        assert!((content.bottom() - manage.bottom() - BADGE_MARGIN).abs() < 0.01);
        assert!((manage.width() - 154.0).abs() < 0.01, "管理页左栏 178 - 2×12 = 154：{manage:?}");
        assert!(
            manage.right() <= 178.0 - BADGE_MARGIN + 0.01,
            "徽标右边不得越过左栏（178 - 12 = 166）：{manage:?}"
        );
        assert!(manage.width() < content.width() * 0.25, "徽标只是紧凑一枚，不遮住侧栏");
        let main_nav = badge_rect(content, 146.0);
        assert!((main_nav.width() - 122.0).abs() < 0.01, "主界面左栏 146 - 2×12 = 122：{main_nav:?}");
        assert!(
            main_nav.right() <= 146.0 - BADGE_MARGIN + 0.01,
            "徽标右边不得越过主界面左栏（146 - 12 = 134）：{main_nav:?}"
        );
        assert!(main_nav.left() >= BADGE_MARGIN - 0.01);
        assert!(main_nav.bottom() <= content.bottom() - BADGE_MARGIN + 0.01);
        // 极窄左栏/极小窗口：保底宽度 96，但始终夹在内容区内。
        let narrow = badge_rect(content, 80.0);
        assert!((narrow.width() - BADGE_MIN_W).abs() < 0.01);
        assert!(content.contains_rect(narrow));
        let tiny_content = screen(90.0, 40.0);
        let tiny = badge_rect(tiny_content, 178.0);
        assert!(tiny_content.contains_rect(tiny), "极小窗口下徽标 {tiny:?} 也不能溢出内容区");
        assert!(tiny.width() <= tiny_content.width() + 0.01 && tiny.height() <= tiny_content.height() + 0.01);
        let edge_content = screen(100.0, 620.0);
        let edge = badge_rect(edge_content, 178.0);
        assert!(edge_content.contains_rect(edge), "内容区比徽标还窄时夹在内容区内：{edge:?}");
    }

    #[test]
    fn check_window_shows_title_status_rows_and_real_progress_bars() {
        let long_name = format!("{}-very-long-name.jar", "a".repeat(120));
        let names = vec![
            "quickshulker-3.1.0-26.3.jar".to_string(),
            "malilib-fabric-26.3-0.30.3.jar".to_string(),
            "fabric-api-0.169.4+26.3.jar".to_string(),
            long_name.clone(),
        ];
        let mut view = TaskView::check(1, names.clone());
        assert_eq!(view.title(), "模组更新检查");
        assert_eq!(view.status_text(), "正在检查更新 · 1 / 4");
        view.apply_check_progress(&check_event(0, 1.0, true));
        view.apply_check_progress(&check_event(1, 0.5, false));
        view.apply_check_progress(&check_event(2, 0.1, false));
        // 同一文件的进度倒退被忽略（单调）
        view.apply_check_progress(&check_event(1, 0.2, false));
        assert!((view.rows[1].fraction - 0.5).abs() < 1e-6);
        assert_eq!(view.rows[0].fraction, 1.0);
        assert!(view.rows[0].done);
        assert_eq!(view.done_count(), 1);
        assert_eq!(view.status_text(), "正在检查更新 · 2 / 4");
        assert_eq!(view.badge_text(), "模组更新检查 · 2 / 4");

        let mut h = Harness::new();
        let out = h.warm(&mut view, false);
        let window = window_rect(h.screen);
        let card_shape = find_card_shape(&out.shapes, WINDOW_W, WINDOW_H)
            .expect("应画出窗口卡片底框");
        // 实机反馈：半透明底会把底下的模组列表透上来叠字，所以悬浮窗口必须是实底。
        assert_eq!(card_shape.fill.a(), 255, "大窗口底色必须不透明（alpha = 255）");
        assert_eq!(card_shape.fill, WINDOW_FILL, "大窗口底色应为实色 WINDOW_FILL");
        assert_eq!(WINDOW_FILL, theme::CARD);
        assert_eq!(WINDOW_FILL.a(), 255);
        assert_eq!(
            card_shape.corner_radius,
            egui::CornerRadius::same(WINDOW_RADIUS),
            "窗口圆角应为 {WINDOW_RADIUS}"
        );
        assert_eq!(card_shape.stroke.color, theme::BORDER);
        let card = card_shape.rect;
        assert!((card.center().x - h.screen.center().x).abs() <= 0.5, "卡片应水平居中：{card:?}");
        assert!((card.center().y - h.screen.center().y).abs() <= 0.5, "卡片应垂直居中：{card:?}");
        assert!(h.screen.contains_rect(card));

        // 标题：我们自己的说法，不再是 HMCL 的「文件更新检查」。
        let title = find_exact(&out.shapes, "模组更新检查");
        assert_eq!(title.len(), 1, "标题应画且只画一次：{title:?}");
        assert!(card.contains_rect(title[0]));
        assert!(title[0].top() < card.top() + 50.0, "标题应在窗口上部");
        assert!(find_text(&out.shapes, "文件更新检查").is_empty(), "旧标题不该再出现");
        assert!(find_text(&out.shapes, "→").is_empty(), "不该再用 HMCL 式箭头前缀");
        assert!(find_exact(&out.shapes, "—").is_empty(), "右上最小化键应是自绘图标，不是裸「—」字符");

        // 标题左侧：42×42 浅薄荷圆角图标块，里面是自绘的 accent_strong 循环箭头（21 点圆弧 + 两笔箭头）。
        let tile = header_icon_rect(window);
        assert!((tile.width() - 42.0).abs() < 0.01 && (tile.height() - 42.0).abs() < 0.01);
        assert!(
            rect_shapes(&out.shapes).iter().any(|r| {
                r.fill == theme::accent_soft()
                    && r.corner_radius == egui::CornerRadius::same(ICON_RADIUS)
                    && (r.rect.min - tile.min).length() < 0.6
                    && (r.rect.width() - tile.width()).abs() < 0.6
                    && (r.rect.height() - tile.height()).abs() < 0.6
            }),
            "标题左侧应有浅薄荷圆角图标块：{tile:?}"
        );
        assert_eq!(
            count_paths(&out.shapes, theme::accent_strong(), 21),
            1,
            "图标块里应画出自绘循环箭头的圆弧"
        );
        assert!(
            count_paths(&out.shapes, theme::accent_strong(), 2) >= 2,
            "图标块里应有箭头折线（两笔倒刺）"
        );

        // 状态：标题下方的浅薄荷胶囊（accent_soft 底）+ accent_strong 文字「正在检查更新 · k / N」。
        let status = find_exact(&out.shapes, "正在检查更新 · 2 / 4");
        assert_eq!(status.len(), 1, "状态应为「正在检查更新 · 2 / 4」：{status:?}");
        assert!(card.contains_rect(status[0]));
        assert!(status[0].top() > title[0].bottom(), "状态胶囊应在标题下方");
        let status_pill = rect_shapes(&out.shapes)
            .into_iter()
            .find(|r| {
                r.fill == theme::accent_soft()
                    && (r.rect.height() - PILL_H).abs() < 0.01
                    && r.rect.contains_rect(status[0])
            })
            .expect("状态文字应落在一枚浅薄荷胶囊里");
        assert!(
            status_pill.rect.left() >= title[0].left() - 0.5,
            "状态胶囊应与标题左对齐"
        );
        assert!(
            (status_pill.rect.left() - title[0].left()).abs() < 0.6,
            "状态胶囊应与标题左对齐：{:?} vs {:?}",
            status_pill.rect,
            title[0]
        );
        assert!(
            status_pill.rect.top() >= title[0].bottom() + 2.5,
            "状态胶囊与标题之间应留出间距，不能叠字：胶囊 {:?}，标题 {:?}",
            status_pill.rect,
            title[0]
        );
        assert!(
            status_pill.rect.bottom() <= window.shrink(WINDOW_PAD).top() + HEADER_H + 0.5,
            "状态胶囊应完整落在头部范围内：{:?}",
            status_pill.rect
        );
        assert_eq!(
            status_pill.corner_radius,
            egui::CornerRadius::same((PILL_H * 0.5).round() as u8),
            "状态胶囊应为圆头"
        );
        let status_text = text_shapes(&out.shapes)
            .into_iter()
            .find(|(text, _, _)| text == "正在检查更新 · 2 / 4")
            .expect("状态文字应画出");
        assert_eq!(status_text.2, theme::accent_strong(), "状态文字应为 accent_strong");
        assert!(
            circle_shapes(&out.shapes).iter().any(|c| {
                c.fill == theme::accent_fill()
                    && (c.radius - 3.0).abs() < 0.01
                    && status_pill.rect.contains(c.center)
            }),
            "运行中的状态胶囊里应有一枚薄荷小圆点"
        );

        // 顶部一条细薄荷强调线（高 3、accent_fill、与内容同宽）。
        assert!(
            rect_shapes(&out.shapes).iter().any(|r| {
                r.fill == theme::accent_fill()
                    && (r.rect.height() - 3.0).abs() < 0.01
                    && (r.rect.width() - (WINDOW_W - 2.0 * WINDOW_PAD)).abs() < 0.6
                    && (r.rect.top() - (card.top() + 1.0)).abs() < 0.6
            }),
            "窗口顶部应有细薄荷强调线"
        );

        // 每行文件名：前三行完整可见，长文件名被截断不撑破窗口
        let all = text_galleys(&out.shapes);
        let mut name_rects = Vec::new();
        for name in &names[..3] {
            let found = find_text(&out.shapes, name);
            assert_eq!(found.len(), 1, "文件名 {name} 应画出来：{found:?}");
            assert!(card.contains_rect(found[0]), "{name} 超出窗口：{:?}", found[0]);
            name_rects.push(found[0]);
        }
        let truncated = all
            .iter()
            .find(|(text, _, _)| text == &long_name)
            .expect("长文件名应画出来");
        assert!(truncated.2, "超长文件名应以省略号截断（galley.elided）");
        assert!(
            truncated.1.width() <= WINDOW_W - 2.0 * WINDOW_PAD + 0.5,
            "截断后的长文件名宽度 {} 不该超过行宽",
            truncated.1.width()
        );
        assert!(card.contains_rect(truncated.1), "截断后的长文件名仍应在窗口内：{:?}", truncated.1);
        name_rects.push(truncated.1);
        // 四行从上到下排
        for pair in name_rects.windows(2) {
            assert!(pair[1].top() > pair[0].top(), "文件名应按列表顺序从上到下");
        }

        // 行卡片：四张圆角小卡片（宽=内容宽、高 52、圆角 10），完成/等待浅灰蓝底，活动行浅薄荷底。
        let inner_w = WINDOW_W - 2.0 * WINDOW_PAD;
        let cards = row_cards(&out.shapes, inner_w);
        assert_eq!(cards.len(), 4, "4 个文件应画 4 张行卡片：{cards:?}");
        for (i, row_card) in cards.iter().enumerate() {
            assert_eq!(
                row_card.corner_radius,
                egui::CornerRadius::same(theme::RADIUS_CONTROL),
                "行卡片圆角应为控件档 10"
            );
            assert!(card.contains_rect(row_card.rect), "第 {i} 张行卡片超出窗口：{:?}", row_card.rect);
            assert!(
                row_card.rect.contains_rect(name_rects[i]),
                "第 {i} 行文件名应落在自己的行卡片内：{:?} vs {:?}",
                name_rects[i],
                row_card.rect
            );
        }
        assert_eq!(cards[0].fill, theme::CARD_HOVER, "已完成行用浅灰蓝底");
        assert_eq!(cards[1].fill, theme::accent_soft(), "活动行用浅薄荷底强调");
        assert_eq!(cards[2].fill, theme::CARD_HOVER);
        assert_eq!(cards[3].fill, theme::CARD_HOVER);
        assert_eq!(cards[0].stroke.color, theme::RULE);
        assert_eq!(cards[3].stroke.color, theme::RULE);
        assert_eq!(
            cards[1].stroke.color,
            theme::hover_fill(theme::accent_soft(), theme::accent_fill(), 0.38),
            "活动行应带一圈淡薄荷描边"
        );
        assert!(
            cards.windows(2).all(|pair| pair[0].rect.bottom() < pair[1].rect.top()),
            "行卡片之间应有间距"
        );

        // 行状态：右侧小标签「完成 / 50% / 10% / 等待」，颜色随状态变化。
        let by_text = |needle: &str| -> Vec<(egui::Rect, egui::Color32)> {
            text_shapes(&out.shapes)
                .into_iter()
                .filter(|(text, _, _)| text == needle)
                .map(|(_, rect, color)| (rect, color))
                .collect()
        };
        let done_labels = by_text("完成");
        assert_eq!(done_labels.len(), 1, "已完成行应带「完成」小标签：{done_labels:?}");
        assert_eq!(done_labels[0].1, theme::TEXT_WEAK);
        assert!(cards[0].rect.contains_rect(done_labels[0].0), "「完成」应落在第一张行卡片内");
        let half = by_text("50%");
        assert_eq!(half.len(), 1, "进行到一半的活动行应显示百分比：{half:?}");
        assert_eq!(half[0].1, theme::accent_strong(), "活动行百分比用 accent_strong");
        assert!(cards[1].rect.contains_rect(half[0].0));
        let ten = by_text("10%");
        assert_eq!(ten.len(), 1);
        assert!(cards[2].rect.contains_rect(ten[0].0));
        let waiting = by_text("等待");
        assert_eq!(waiting.len(), 1, "未开始的行应标「等待」：{waiting:?}");
        assert_eq!(waiting[0].1, theme::TEXT_FAINT);
        assert!(cards[3].rect.contains_rect(waiting[0].0));

        // 行首状态小圆点：完成=浅绿圆底对勾（accent_strong 3 点折线）；等待=空心细环。
        let done_name = text_shapes(&out.shapes)
            .into_iter()
            .find(|(text, _, _)| text == &names[0])
            .expect("已完成行文件名应画出");
        assert_eq!(done_name.2, theme::TEXT_WEAK, "已完成行文件名灰显");
        let active_name = text_shapes(&out.shapes)
            .into_iter()
            .find(|(text, _, _)| text == &names[1])
            .expect("活动行文件名应画出");
        assert_eq!(active_name.2, theme::TEXT, "活动行文件名用正文色");
        assert_eq!(
            count_paths(&out.shapes, theme::accent_strong(), 3),
            1,
            "已完成行应画一枚 accent_strong 对勾"
        );
        let circles = circle_shapes(&out.shapes);
        assert!(
            circles.iter().any(|c| c.fill == theme::accent_soft()
                && (c.radius - 7.5).abs() < 0.01
                && cards[0].rect.contains(c.center)),
            "已完成行应有浅绿圆底"
        );
        assert!(
            circles.iter().any(|c| c.fill == theme::CARD
                && (c.radius - 7.5).abs() < 0.01
                && cards[1].rect.contains(c.center)),
            "活动行应有白底圆点"
        );
        assert!(
            circles.iter().any(|c| c.fill == egui::Color32::TRANSPARENT
                && c.stroke.color == theme::BORDER
                && cards[3].rect.contains(c.center)),
            "等待行应有空心细环"
        );

        // 进度条：4 条 TRACK 轨道 + 3 条 accent_fill 填充（第 4 行还没开始），都嵌在行卡片内。
        let tracks = bars(&out.shapes, theme::TRACK);
        let fills = bars(&out.shapes, theme::accent_fill());
        assert_eq!(tracks.len(), 4, "4 个文件应有 4 条进度条轨道：{tracks:?}");
        assert_eq!(fills.len(), 3, "已完成/进行中的 3 行应有填充：{fills:?}");
        let bar_w = inner_w - 2.0 * ROW_PAD_X;
        for (i, track) in tracks.iter().enumerate() {
            assert!((track.width() - bar_w).abs() < 0.5, "轨道应撑满行卡片内宽：{track:?}");
            assert!(card.contains_rect(*track));
            assert!(cards[i].rect.contains_rect(*track), "第 {i} 条轨道应在自己的行卡片内");
            assert!(track.top() > name_rects[i].bottom(), "进度条应在对应文件名下方");
            assert!(track.bottom() < cards[i].rect.bottom(), "进度条应在行卡片底边之上");
            let want = view.rows[i].fraction;
            if want > 0.0 {
                let fill = fills[i];
                assert!((fill.left() - track.left()).abs() < 0.01, "填充应从轨道左端开始");
                let ratio = fill.width() / track.width();
                assert!(
                    (ratio - want).abs() < 0.01,
                    "第 {i} 行进度条宽度比例应为 {want}，实际 {ratio}（{} / {}）",
                    fill.width(),
                    track.width()
                );
            }
        }
        assert!(tracks[0].bottom() < tracks[1].top() && tracks[1].bottom() < tracks[2].top());
        assert!(tracks[3].top() > tracks[2].bottom());

        // 底栏：细分隔线、右侧白底细边的次按钮「取消」；检查阶段不显示下载速度——
        // 左侧没有速度胶囊、没有下载小图标，也没有「速度」「0 B/s」等任何速度文字。
        assert!(
            has_hline(
                &out.shapes,
                theme::RULE,
                list_rect(window).bottom() + FOOTER_GAP * 0.5,
                window.shrink(WINDOW_PAD).left(),
                window.shrink(WINDOW_PAD).right(),
            ),
            "列表与底栏之间应有细 RULE 分隔线"
        );
        assert!(find_exact(&out.shapes, "速度").is_empty(), "检查阶段底栏不该有「速度」小标签");
        assert!(find_exact(&out.shapes, "0 B/s").is_empty(), "检查阶段不该显示「0 B/s」");
        let all_texts = texts(&out.shapes);
        assert!(
            all_texts.iter().all(|(text, _)| !text.contains("B/s") && !text.contains("KB/s") && !text.contains("MB/s")),
            "检查阶段不该出现任何速度文字：{all_texts:?}"
        );
        let inner = window.shrink(WINDOW_PAD);
        let cancel_btn = cancel_button_rect(window);
        let footer_left = egui::Rect::from_min_max(
            egui::pos2(inner.left(), inner.bottom() - FOOTER_H),
            egui::pos2(cancel_btn.left() - 8.0, inner.bottom()),
        );
        assert!(
            rect_shapes(&out.shapes).iter().all(|r| {
                !(r.fill == theme::CARD_HOVER
                    && (r.rect.height() - SPEED_H).abs() < 0.01
                    && r.rect.intersects(footer_left))
            }),
            "检查阶段底栏左侧不该画速度胶囊：{footer_left:?}"
        );
        let footer_texts: Vec<(String, egui::Rect, egui::Color32)> = text_shapes(&out.shapes)
            .into_iter()
            .filter(|(_, rect, _)| footer_left.contains_rect(*rect))
            .collect();
        assert!(footer_texts.is_empty(), "检查阶段底栏左侧应留空，不该排版任何文字：{footer_texts:?}");
        // 速度小箭头（四笔 accent_strong 短线）不画：accent_strong 的 2 点折线只剩头部循环箭头的两笔倒刺。
        assert_eq!(
            count_paths(&out.shapes, theme::accent_strong(), 2),
            2,
            "检查阶段不该画底栏速度图标（只剩头部循环箭头的两笔倒刺）"
        );
        let cancel = find_exact(&out.shapes, "取消");
        assert_eq!(cancel.len(), 1);
        assert!(cancel_btn.contains_rect(cancel[0]), "取消文字应落在右下按钮内");
        assert!(cancel[0].center().x > card.center().x, "取消应在底栏右侧");
        assert!(tracks[3].bottom() < cancel[0].top(), "底栏应在列表下方");
        assert_eq!(view.rows.iter().filter(|row| row.dismissed).count(), 0, "检查阶段不隐藏任何行");
        let cancel_shape = rect_shapes(&out.shapes)
            .into_iter()
            .find(|r| {
                (r.rect.min - cancel_btn.min).length() < 0.6
                    && (r.rect.width() - CANCEL_W).abs() < 0.6
                    && (r.rect.height() - FOOTER_H).abs() < 0.6
            })
            .expect("右下应画出取消按钮底");
        assert_eq!(cancel_shape.fill, theme::CARD, "次按钮应为白底");
        assert_eq!(cancel_shape.stroke.color, theme::BORDER, "次按钮应为 BORDER 细边");
        assert_eq!(cancel_shape.corner_radius, egui::CornerRadius::same(theme::RADIUS_CONTROL));
        // 右上最小化键：自绘的向下折角箭头（V 形两笔斜线，开口朝上、尖端朝下），不是文字也不是旧横线。
        let _ = collapse_chevron(&out.shapes, window, theme::TEXT_WEAK);
    }

    #[test]
    fn completion_state_holds_then_closes_with_and_without_animation() {
        for animate in [false, true] {
            let mut h = Harness::new();
            let mut view = TaskView::check(1, vec!["a.jar".into(), "b.jar".into()]);
            view.apply_check_progress(&check_event(0, 1.0, true));
            view.apply_check_progress(&check_event(1, 1.0, true));
            assert_eq!(view.status_text(), "正在检查更新 · 2 / 2");
            let _ = h.warm(&mut view, animate);
            // 关动画：第一帧就是终态；开动画：0.14s 淡入，到 0.2s 已完全不透明
            assert_eq!(view.appear_alpha(10.0, false), 1.0);
            assert_eq!(view.appear_alpha(10.0, true), 0.0);
            assert_eq!(view.appear_alpha(10.2, true), 1.0);
            assert_eq!(view.appear_alpha(10.2, false), 1.0);

            view.finish();
            assert!(view.is_finishing());
            assert_eq!(view.status_text(), "检查完成 · 2 / 2");
            h.now = 10.2;
            // 完成态第一帧：钉住停留起点，显示「检查完成 · 2 / 2」且进度条全满
            let (action, out) = h.frame(&mut view, animate, vec![]);
            assert!(action.is_none(), "完成态不该立刻关：{action:?}");
            let done = find_exact(&out.shapes, "检查完成 · 2 / 2");
            assert_eq!(done.len(), 1, "animate={animate} 完成态应显示「检查完成 · 2 / 2」");
            let tracks = bars(&out.shapes, theme::TRACK);
            let fills = bars(&out.shapes, theme::accent_fill());
            assert_eq!(tracks.len(), 2);
            assert_eq!(fills.len(), 2, "完成态所有行都应画满");
            for (track, fill) in tracks.iter().zip(fills.iter()) {
                assert!((fill.width() - track.width()).abs() < 0.01, "完成态进度条应全满");
            }
            // 完成态：状态胶囊里的小圆点换成对勾，两行也各有一枚完成对勾（共 3 条 accent_strong 对勾）。
            assert_eq!(
                count_paths(&out.shapes, theme::accent_strong(), 3),
                3,
                "animate={animate} 完成态应有状态胶囊对勾 + 两行完成对勾"
            );
            assert!(
                !circle_shapes(&out.shapes)
                    .iter()
                    .any(|c| c.fill == theme::accent_fill() && (c.radius - 3.0).abs() < 0.01),
                "完成态状态胶囊里不该还留着运行中的薄荷圆点"
            );
            // 两行都标「完成」，状态文字是 accent_strong。
            assert_eq!(find_exact(&out.shapes, "完成").len(), 2, "两行都应标「完成」");
            let status_text = text_shapes(&out.shapes)
                .into_iter()
                .find(|(text, _, _)| text == "检查完成 · 2 / 2")
                .expect("完成态状态文字应画出");
            assert_eq!(status_text.2, theme::accent_strong());
            // 右下按钮：完成停留时是薄荷实心主按钮「关闭」，不再画「取消」。
            assert!(find_exact(&out.shapes, "关闭").len() == 1, "完成态右下按钮应为「关闭」");
            assert!(find_exact(&out.shapes, "取消").is_empty());
            let close_btn = cancel_button_rect(window_rect(h.screen));
            let primary = rect_shapes(&out.shapes)
                .into_iter()
                .find(|r| {
                    (r.rect.min - close_btn.min).length() < 0.6
                        && (r.rect.width() - CANCEL_W).abs() < 0.6
                        && (r.rect.height() - FOOTER_H).abs() < 0.6
                })
                .expect("完成态应画出关闭按钮底");
            assert_eq!(primary.fill, theme::accent_fill(), "完成态按钮应为薄荷实心主按钮");
            assert_eq!(primary.stroke, egui::Stroke::NONE);
            assert_eq!(view.progress_k(), 2);
            assert_eq!(view.badge_text(), "模组更新检查 · 2 / 2");

            // 0.70s 后仍在停留
            h.now = 10.90;
            let (action, out) = h.frame(&mut view, animate, vec![]);
            assert!(action.is_none(), "停留期内不该关：{action:?}");
            assert_eq!(find_exact(&out.shapes, "检查完成 · 2 / 2").len(), 1);

            // 0.76s（> 0.75s）到期：交回 Close，不再画任何东西
            h.now = 10.96;
            let (action, out) = h.frame(&mut view, animate, vec![]);
            assert_eq!(action, Some(TaskAction::Close), "animate={animate} 停留结束应返回 Close");
            assert!(find_text(&out.shapes, "检查完成 · 2 / 2").is_empty(), "到期后不该再画窗口");
            assert!(find_card(&out.shapes, WINDOW_W, WINDOW_H).is_none());
        }
    }

    #[test]
    fn minimizing_shows_a_bottom_left_badge_and_clicking_restores() {
        let mut h = Harness::new();
        let mut ctrl = TaskController::default();
        let (generation, _token) = ctrl.begin_check(vec![
            "a.jar".into(),
            "b.jar".into(),
            "c.jar".into(),
            "d.jar".into(),
        ]);
        ctrl.on_scan_progress(generation, &check_event(0, 1.0, true));
        ctrl.on_scan_progress(generation, &check_event(1, 0.5, false));

        {
            let view = ctrl.view_mut().unwrap();
            let out = h.warm(view, false);
            assert_eq!(find_exact(&out.shapes, "正在检查更新 · 2 / 4").len(), 1);
            let min_btn = minimize_button_rect(window_rect(h.screen));
            assert!(min_btn.center().x > h.screen.center().x, "最小化按钮应在窗口右上");
            let _ = h.click(view, false, min_btn.center());
            assert!(view.minimized, "点右上最小化键应收起到左下角徽标");

            // 徽标是另一个 Area：第一帧 sizing pass，第二帧才出图形
            let _ = h.frame(view, false, vec![]);
            let out = h.frame(view, false, vec![]).1;
            assert!(
                find_text(&out.shapes, "正在检查更新 · 2 / 4").is_empty(),
                "最小化后大窗口不该再画"
            );
            assert!(find_exact(&out.shapes, "取消").is_empty(), "最小化后不该画大窗口的取消键");
            assert!(
                find_card(&out.shapes, WINDOW_W, WINDOW_H).is_none(),
                "最小化后大窗口底框不该还在"
            );

            // 左下角徽标：管理页左栏 178 宽 → 徽标 154×56，左边距 12、下边距 12，右边不越过左栏。
            let badge = badge_rect(h.screen, h.nav_width);
            assert!(h.screen.contains_rect(badge));
            assert!((badge.width() - 154.0).abs() < 0.01, "178 左栏下徽标宽应为 154：{badge:?}");
            assert!((badge.left() - BADGE_MARGIN).abs() < 0.01);
            assert!((h.screen.bottom() - badge.bottom() - BADGE_MARGIN).abs() < 0.01);
            assert!(
                badge.right() <= 178.0 - BADGE_MARGIN + 0.01,
                "徽标右边 {:?} 不得越过左栏（178 - 12 = 166）",
                badge.right()
            );
            let badge_card =
                find_card(&out.shapes, badge.width(), BADGE_H).expect("应画出徽标底框");
            assert!((badge_card.min - badge.min).length() < 1.0, "徽标应贴在左下角：{badge_card:?}");
            let badge_shape = find_card_shape(&out.shapes, badge.width(), BADGE_H)
                .expect("应画出徽标底框");
            assert_eq!(badge_shape.fill.a(), 255, "徽标底色也必须不透明（alpha = 255）");
            assert_eq!(badge_shape.fill, WINDOW_FILL);
            assert_eq!(
                badge_shape.corner_radius,
                egui::CornerRadius::same(BADGE_RADIUS),
                "徽标应与浮层同一档圆角（RADIUS_CARD = 14）"
            );
            assert_eq!(view.badge_text(), "模组更新检查 · 2 / 4");
            // 紧凑两行：第一行标题「模组更新检查」，第二行进度「2 / 4」；都完整、不省略、不越出徽标。
            let badge_title = find_exact(&out.shapes, "模组更新检查");
            assert_eq!(badge_title.len(), 1, "徽标第一行应为标题「模组更新检查」：{badge_title:?}");
            let badge_progress = find_exact(&out.shapes, "2 / 4");
            assert_eq!(badge_progress.len(), 1, "徽标第二行应为进度「2 / 4」：{badge_progress:?}");
            assert!(badge.contains_rect(badge_title[0]), "徽标标题 {:?} 越出徽标 {badge:?}", badge_title[0]);
            assert!(badge.contains_rect(badge_progress[0]), "徽标进度 {:?} 越出徽标 {badge:?}", badge_progress[0]);
            let galleys = text_galleys(&out.shapes);
            let title_galley = galleys
                .iter()
                .find(|(text, _, _)| text == "模组更新检查")
                .expect("徽标标题应画出");
            assert!(!title_galley.2, "178 左栏下徽标标题应完整显示，不能被省略号截断");
            let progress_galley = galleys
                .iter()
                .find(|(text, _, _)| text == "2 / 4")
                .expect("徽标进度数字应画出");
            assert!(!progress_galley.2, "徽标进度数字应完整显示");
            assert!(
                badge_title[0].bottom() <= badge_progress[0].top() + 0.01,
                "徽标两行不能重叠：标题 {:?}，进度 {:?}",
                badge_title[0],
                badge_progress[0]
            );
            assert!(
                badge_title[0].left() >= badge.left() + 32.0,
                "徽标文字应在进度环右侧：{:?}",
                badge_title[0]
            );
            assert!(
                badge_progress[0].left() >= badge.left() + 32.0,
                "徽标进度数字应在进度环右侧：{:?}",
                badge_progress[0]
            );
            // 徽标里的细进度条：整体完成度 = (1 + 0.5) / 4 = 0.375；轨道在文字列下方、不越出徽标。
            let badge_tracks = bars_h(&out.shapes, theme::TRACK, 4.0);
            let badge_fills = bars_h(&out.shapes, theme::accent_fill(), 4.0);
            assert_eq!(badge_tracks.len(), 1, "徽标应有一条细进度条");
            assert_eq!(badge_fills.len(), 1, "徽标应有进度填充");
            assert!(
                badge.contains_rect(badge_tracks[0]),
                "徽标进度条 {:?} 越出徽标 {badge:?}",
                badge_tracks[0]
            );
            assert!(
                badge_tracks[0].top() >= badge_progress[0].bottom(),
                "进度条应在进度数字下方：条 {:?}，数字 {:?}",
                badge_tracks[0],
                badge_progress[0]
            );
            assert!(
                (badge_tracks[0].left() - badge_title[0].left()).abs() < 0.6,
                "进度条应与两行文字左对齐"
            );
            let ratio = badge_fills[0].width() / badge_tracks[0].width();
            let want = view.overall_fraction();
            assert!((want - 0.375).abs() < 1e-4);
            assert!((ratio - want).abs() < 0.01, "徽标进度条比例应为 {want}，实际 {ratio}");

            // 悬停反馈：指针压上来时整枚徽标内底在实白与 CARD_HOVER 之间过渡（实色，不透底）。
            let _ = h.frame(view, false, vec![]);
            let _ = h.frame(view, false, vec![egui::Event::PointerMoved(badge.center())]);
            h.now += 0.4;
            let out_hover = h
                .frame(view, false, vec![egui::Event::PointerMoved(badge.center())])
                .1;
            assert!(
                rect_shapes(&out_hover.shapes).iter().any(|r| {
                    r.fill == theme::CARD_HOVER
                        && (r.rect.width() - (badge.width() - 2.0)).abs() < 0.6
                        && (r.rect.height() - (BADGE_H - 2.0)).abs() < 0.6
                        && (r.rect.min - (badge.min + egui::vec2(1.0, 1.0))).length() < 0.6
                }),
                "悬停徽标时应有整枚实色微亮底（CARD_HOVER）"
            );

            // 点击徽标恢复大窗口
            let _ = h.click(view, false, badge.center());
            assert!(!view.minimized, "点徽标应恢复大窗口");
            // 大窗口 Area 重新出现，同样要两帧才出图形
            let _ = h.frame(view, false, vec![]);
            let out = h.frame(view, false, vec![]).1;
            assert_eq!(find_exact(&out.shapes, "正在检查更新 · 2 / 4").len(), 1);
            assert!(
                find_exact(&out.shapes, "2 / 4").is_empty(),
                "恢复后徽标不该还在"
            );

            // 再次最小化
            let _ = h.click(view, false, min_btn.center());
            assert!(view.minimized, "恢复后还能再次最小化");
            let _ = h.frame(view, false, vec![]);
            let out = h.frame(view, false, vec![]).1;
            assert_eq!(find_exact(&out.shapes, "模组更新检查").len(), 1);
            assert_eq!(find_exact(&out.shapes, "2 / 4").len(), 1);
            assert!(find_exact(&out.shapes, "正在检查更新 · 2 / 4").is_empty());
        }

        // 最小化状态下后台完成：徽标直接消失，不进入大窗口的完成停留
        assert!(ctrl.accept_updates(generation));
        assert!(
            ctrl.view.is_none() && !ctrl.is_active(),
            "最小化时任务完成应直接收起徽标"
        );
        // 最小化状态下取消/更新完成：同样不留徽标
        let mut ctrl2 = TaskController::default();
        let (g2, _t2) = ctrl2.begin_update(vec![TaskFile {
            filename: "a.jar".into(),
            total_bytes: Some(10),
        }]);
        ctrl2.view_mut().unwrap().minimized = true;
        assert!(ctrl2.accept_updated(g2));
        assert!(ctrl2.view.is_none(), "最小化时更新完成同样直接收起徽标");
        let mut ctrl3 = TaskController::default();
        let (g3, token3) = ctrl3.begin_check(vec!["b.jar".into()]);
        ctrl3.view_mut().unwrap().minimized = true;
        assert_eq!(ctrl3.cancel(), CancelOutcome::Cancelled(TaskKind::Check));
        assert!(token3.is_cancelled(), "最小化时取消仍会置位令牌");
        assert!(ctrl3.view.is_none(), "取消后徽标立即消失");
        assert!(!ctrl3.accept_updates(g3));
    }

    #[test]
    fn badge_fits_the_main_sidebar_and_switches_title_for_updates() {
        // 主界面左栏只有 146 宽：徽标宽 122（146 - 2×12），两行文字仍完整、不越界。
        let mut h = Harness::new();
        h.nav_width = 146.0;
        let mut view = TaskView::check(3, vec!["a.jar".into(), "b.jar".into(), "c.jar".into()]);
        view.minimized = true;
        let out = h.warm(&mut view, false);
        let badge = badge_rect(h.screen, 146.0);
        assert!((badge.width() - 122.0).abs() < 0.01, "146 左栏下徽标应为 122 宽：{badge:?}");
        assert!(
            badge.right() <= 146.0 - BADGE_MARGIN + 0.01,
            "徽标右边 {:?} 越过主界面左栏（146 - 12 = 134）",
            badge.right()
        );
        assert!(badge.left() >= BADGE_MARGIN - 0.01);
        assert!((h.screen.bottom() - badge.bottom() - BADGE_MARGIN).abs() < 0.01);
        let card = find_card(&out.shapes, badge.width(), BADGE_H).expect("应画出 122 宽的徽标底框");
        assert!((card.min - badge.min).length() < 1.0);
        let title = find_exact(&out.shapes, "模组更新检查");
        assert_eq!(title.len(), 1, "主界面左栏下徽标标题也应完整画出：{title:?}");
        let progress = find_exact(&out.shapes, "1 / 3");
        assert_eq!(progress.len(), 1, "徽标进度应为「1 / 3」：{progress:?}");
        assert!(badge.contains_rect(title[0]), "标题 {:?} 越出徽标 {badge:?}", title[0]);
        assert!(badge.contains_rect(progress[0]), "进度 {:?} 越出徽标 {badge:?}", progress[0]);
        let galleys = text_galleys(&out.shapes);
        for needle in ["模组更新检查", "1 / 3"] {
            let g = galleys
                .iter()
                .find(|(text, _, _)| text == needle)
                .expect("徽标文字应画出");
            assert!(!g.2, "146 左栏下「{needle}」不能被省略号截断");
            assert!(
                g.1.width() <= badge.width() - 2.0 * BADGE_MARGIN + 0.01,
                "「{needle}」宽度 {} 放不进 122 宽徽标",
                g.1.width()
            );
        }
        // 文字列与进度条右沿都留在徽标内边距里。
        let track = bars_h(&out.shapes, theme::TRACK, 4.0);
        assert_eq!(track.len(), 1);
        assert!(
            track[0].right() <= badge.right() - 10.0,
            "进度条右沿 {:?} 应留在徽标内边距里（徽标右边 {}）",
            track[0].right(),
            badge.right()
        );
        assert!(
            title[0].right() <= badge.right() - 8.0,
            "标题右沿 {:?} 应留在徽标内（徽标右边 {}）",
            title[0].right(),
            badge.right()
        );

        // 下载阶段：第一行「模组更新」，第二行「1 / 3」，仍装在 122 宽徽标内。
        let mut update = TaskView::update(
            4,
            vec![
                TaskFile {
                    filename: "a-new.jar".into(),
                    total_bytes: Some(100),
                },
                TaskFile {
                    filename: "b-new.jar".into(),
                    total_bytes: Some(100),
                },
                TaskFile {
                    filename: "c-new.jar".into(),
                    total_bytes: Some(100),
                },
            ],
        );
        update.minimized = true;
        let out = h.warm(&mut update, false);
        let title = find_exact(&out.shapes, "模组更新");
        assert_eq!(title.len(), 1, "下载阶段徽标第一行应为「模组更新」：{title:?}");
        let progress = find_exact(&out.shapes, "1 / 3");
        assert_eq!(progress.len(), 1, "下载阶段徽标第二行应为「1 / 3」：{progress:?}");
        assert!(badge.contains_rect(title[0]) && badge.contains_rect(progress[0]));
        assert!(
            find_exact(&out.shapes, "模组更新检查").is_empty(),
            "下载阶段徽标不该还写「模组更新检查」"
        );
        let galleys = text_galleys(&out.shapes);
        let title_g = galleys
            .iter()
            .find(|(text, _, _)| text == "模组更新")
            .expect("「模组更新」应画出");
        assert!(!title_g.2, "下载阶段徽标标题不能被省略号截断");
        assert_eq!(update.badge_text(), "模组更新 · 1 / 3");
        assert_eq!(update.badge_progress_text(), "1 / 3");
    }

    #[test]
    fn cancel_button_cancels_the_token_and_invalidates_late_results() {
        let mut h = Harness::new();
        let mut ctrl = TaskController::default();
        let (generation, token) = ctrl.begin_check(vec!["a.jar".into(), "b.jar".into()]);
        let action = {
            let view = ctrl.view_mut().unwrap();
            let out = h.warm(view, false);
            let cancel_text = find_exact(&out.shapes, "取消");
            assert_eq!(cancel_text.len(), 1);
            let pos = cancel_text[0].center();
            let btn = cancel_button_rect(window_rect(h.screen));
            assert!(btn.contains(pos), "取消文字 {pos:?} 应落在按钮 {btn:?} 内");
            h.click(view, false, pos)
        };
        assert_eq!(action, Some(TaskAction::Cancel), "点取消应返回 Cancel 动作");
        assert!(!token.is_cancelled(), "绘制只交回动作，置位由 controller/App 负责");

        assert_eq!(ctrl.cancel(), CancelOutcome::Cancelled(TaskKind::Check));
        assert!(token.is_cancelled(), "取消应置位共享令牌");
        assert!(!ctrl.is_active(), "取消后窗口/徽标应立刻收起");
        assert!(!ctrl.accept_updates(generation), "取消后迟到的 ModUpdates 不该被接受");
        assert_eq!(ctrl.cancel(), CancelOutcome::None, "重复点取消安全");

        // 取消后立刻开新一轮：新代号，旧消息一律不认
        let (next_generation, next_token) = ctrl.begin_check(vec!["c.jar".into()]);
        assert!(next_generation > generation);
        assert!(!next_token.is_cancelled());
        ctrl.on_scan_progress(generation, &check_event(0, 1.0, true));
        {
            let view = ctrl.view.as_ref().unwrap();
            assert_eq!(view.rows[0].fraction, 0.0, "旧代号的进度不该动新一轮");
            assert!(view.is_running());
        }
        assert!(!ctrl.accept_updates(generation), "旧代号的结果不该影响新一轮");
        assert!(ctrl.accept_updates(next_generation));
    }

    #[test]
    fn update_stage_tracks_real_bytes_speed_and_failure_then_holds() {
        let mut h = Harness::new();
        let mut ctrl = TaskController::default();
        let files = vec![
            TaskFile {
                filename: "sodium-2.0.0.jar".into(),
                total_bytes: Some(1000),
            },
            TaskFile {
                filename: "lithium-0.15.jar".into(),
                total_bytes: Some(2000),
            },
        ];
        let (generation, token) = ctrl.begin_update(files);
        {
            let view = ctrl.view.as_ref().unwrap();
            assert_eq!(view.title(), "模组更新", "下载阶段标题换成「模组更新」");
            assert_eq!(view.status_text(), "正在更新模组 · 1 / 2");
            assert_eq!(view.badge_text(), "模组更新 · 1 / 2");
            assert_eq!(view.speed_text(10.0), "0 B/s");
            assert_eq!(view.rows.len(), 2);
        }

        // 第一个文件：0 → 200 → 300 → 500 字节（总大小 1000）。速度显示按固定节奏刷新：
        // 10.0s 首次收到字节 → 首窗 0.3s → 10.5s 的第一次发布直接取窗口平均。
        ctrl.on_update_file(generation, 0, "sodium-2.0.0.jar", Some(1000));
        ctrl.on_update_bytes(generation, 0, 10.0);
        ctrl.on_update_bytes(generation, 200, 10.0);
        ctrl.on_update_bytes(generation, 300, 10.25);
        assert_eq!(
            ctrl.view.as_ref().unwrap().speed_text(10.25),
            "0 B/s",
            "首窗（0.3s）内只累计、不改显示"
        );
        ctrl.on_update_bytes(generation, 500, 10.5);
        {
            let view = ctrl.view.as_ref().unwrap();
            assert!((view.rows[0].fraction - 0.5).abs() < 1e-4, "500/1000 应画一半");
            // 首窗：500 字节 / 0.5s = 1000 B/s（首个读数直接用窗口平均）
            assert!((view.speed.speed_at(10.5) - 1000.0).abs() < 1.0, "速度应为 1000 B/s：{}", view.speed.speed_at(10.5));
            assert_eq!(view.speed_text(10.5), "1000 B/s");
            assert_eq!(view.speed_text(10.6), "1000 B/s");
            // 停住超过 0.9s 没有新字节 → 0 B/s
            assert_eq!(view.speed_text(11.5), "0 B/s");
        }

        // 渲染：第一行进度条一半，速度文字实时显示
        h.now = 10.6;
        let out = {
            let view = ctrl.view_mut().unwrap();
            h.warm(view, false)
        };
        let tracks = bars(&out.shapes, theme::TRACK);
        let fills = bars(&out.shapes, theme::accent_fill());
        assert_eq!(tracks.len(), 2);
        assert_eq!(fills.len(), 1, "只有第一行有进度");
        assert!((fills[0].width() / tracks[0].width() - 0.5).abs() < 0.01);
        assert_eq!(find_exact(&out.shapes, "1000 B/s").len(), 1, "底栏应显示实时速度");
        assert_eq!(find_exact(&out.shapes, "正在更新模组 · 1 / 2").len(), 1);
        assert_eq!(find_exact(&out.shapes, "模组更新").len(), 1, "下载阶段标题应为「模组更新」");
        assert!(find_text(&out.shapes, "模组更新检查").is_empty(), "下载阶段不再叫「模组更新检查」");
        // 更新下载运行中：底栏左侧有速度胶囊（下载小图标 + 「速度」+ 正文色数值）。
        let speed_label = find_exact(&out.shapes, "速度");
        assert_eq!(speed_label.len(), 1, "下载中应带「速度」小标签");
        let speed_value = find_exact(&out.shapes, "1000 B/s");
        let speed_capsule = rect_shapes(&out.shapes)
            .into_iter()
            .find(|r| {
                r.fill == theme::CARD_HOVER
                    && (r.rect.height() - SPEED_H).abs() < 0.01
                    && r.rect.contains_rect(speed_value[0])
                    && r.rect.contains_rect(speed_label[0])
            })
            .expect("下载中速度读数应装在一枚小胶囊里");
        assert_eq!(speed_capsule.stroke.color, theme::RULE);
        assert_eq!(speed_capsule.corner_radius, egui::CornerRadius::same((SPEED_H * 0.5) as u8));
        assert_eq!(
            speed_capsule.rect.left(),
            window_rect(h.screen).shrink(WINDOW_PAD).left(),
            "速度胶囊应与内容左边对齐"
        );
        assert_eq!(
            text_shapes(&out.shapes).into_iter().find(|(t, _, _)| t == "速度").unwrap().2,
            theme::TEXT_WEAK,
            "「速度」小标签用 TEXT_WEAK"
        );
        assert_eq!(count_paths(&out.shapes, theme::accent_strong(), 2), 6, "下载中应有头部循环箭头的两笔倒刺 + 速度小箭头的四笔短线");
        // 正在下载的第一行：浅薄荷活动卡片 + 50% 小标签；第二行等待中。
        let window = window_rect(h.screen);
        let cards = row_cards(&out.shapes, WINDOW_W - 2.0 * WINDOW_PAD);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].fill, theme::accent_soft(), "正在下载的行应用浅薄荷底强调");
        assert_eq!(cards[1].fill, theme::CARD_HOVER, "还没开始的行用浅灰蓝底");
        assert_eq!(find_exact(&out.shapes, "50%").len(), 1, "下载到一半应显示 50%");
        assert_eq!(find_exact(&out.shapes, "等待").len(), 1, "未开始的行应标「等待」");
        assert_eq!(
            text_shapes(&out.shapes).into_iter().find(|(t, _, _)| t == "1000 B/s").unwrap().2,
            theme::TEXT,
            "速度数值用正文色"
        );
        assert!(window.contains_rect(cards[0].rect) && window.contains_rect(cards[1].rect));

        // 第一个文件完成，开始第二个：总速度延续，当前文件字节从 0 重新算
        ctrl.on_update_done(generation, 0, true);
        ctrl.on_update_file(generation, 1, "lithium-0.15.jar", Some(2000));
        ctrl.on_update_bytes(generation, 1000, 11.0);
        {
            let view = ctrl.view.as_ref().unwrap();
            assert_eq!(view.status_text(), "正在更新模组 · 2 / 2");
            assert!(view.rows[0].done);
            assert_eq!(view.rows[0].fraction, 1.0);
            // 成功更新的模组立即移出下载列表（索引与总计数不变）：活动行推进到下一个待更新的模组。
            assert!(view.rows[0].dismissed, "成功更新完的模组应标记为已移出下载列表");
            assert!(!view.rows[1].dismissed);
            assert_eq!(view.active, 1, "活动行应推进到下一个待更新的模组");
            assert_eq!(view.progress_k(), 2, "状态行序号仍按原始索引算");
            assert_eq!(view.badge_progress_text(), "2 / 2");
            assert!(
                (view.overall_fraction() - 0.75).abs() < 1e-4,
                "总进度含已移出的成功行：(1 + 0.5) / 2，实际 {}",
                view.overall_fraction()
            );
            assert!((view.rows[1].fraction - 0.5).abs() < 1e-4, "1000/2000 应画一半");
            // 换文件不重置刷新节奏与当前窗口：上一次发布在 10.5s，下一次刷新点是 11.3s；
            // 11.0s 还没到刷新点，显示值仍是上一次发布的 1000 B/s。
            let bps = view.speed.speed_at(11.0);
            assert!((bps - 1000.0).abs() < 1e-3, "刷新点之前应保持上一次发布的值：{bps}");
            assert_eq!(view.speed_text(11.0), "1000 B/s");
        }
        h.now = 11.05;
        let out = {
            let view = ctrl.view_mut().unwrap();
            h.frame(view, false, vec![]).1
        };
        assert_eq!(find_exact(&out.shapes, "1000 B/s").len(), 1, "刷新点之前底栏仍显示上一次发布的速度");
        // 第一行（已成功更新）已移出下载列表：窗口里只剩第二行，进度条/填充也只剩这一行。
        assert!(
            find_text(&out.shapes, "sodium-2.0.0.jar").is_empty(),
            "已成功更新的模组应移出下载列表，不再出现在窗口里：{:?}",
            find_text(&out.shapes, "sodium-2.0.0.jar")
        );
        assert!(find_exact(&out.shapes, "完成").is_empty(), "更新阶段成功行直接移出，不再留「完成」标签");
        let cards = row_cards(&out.shapes, WINDOW_W - 2.0 * WINDOW_PAD);
        assert_eq!(cards.len(), 1, "成功行移出后列表只剩第二行：{cards:?}");
        assert_eq!(cards[0].fill, theme::accent_soft(), "剩下正在下载的第二行是活动行");
        let tracks = bars(&out.shapes, theme::TRACK);
        let fills = bars(&out.shapes, theme::accent_fill());
        assert_eq!(tracks.len(), 1, "轨道只剩第二行");
        assert_eq!(fills.len(), 1, "填充只剩第二行");
        assert!((fills[0].width() / tracks[0].width() - 0.5).abs() < 0.01, "第二行 1000/2000 应为一半");
        assert!(cards[0].rect.contains_rect(tracks[0]), "进度条应在第二行卡片内");
        assert_eq!(find_exact(&out.shapes, "50%").len(), 1, "第二行下载到一半应显示 50%");
        assert_eq!(find_text(&out.shapes, "lithium-0.15.jar").len(), 1, "第二行文件名仍可见");
        assert!(find_text(&out.shapes, "等待").is_empty(), "只剩正在下载的一行，不该有「等待」");
        assert_eq!(find_exact(&out.shapes, "正在更新模组 · 2 / 2").len(), 1, "状态行序号不因行移出而回退");
        let window = window_rect(h.screen);
        assert!(window.contains_rect(cards[0].rect));

        // 到下一个刷新点（11.3s）：窗口 10.5→11.3 内新增 1100 字节（换文件前的 500 已在基数里，
        // 换文件后走的 1000 + 这次的 100），窗口平均 1100/0.8 = 1375 B/s；
        // 与上一次发布的 1000 B/s 平滑：1000*0.6 + 1375*0.4 = 1150 B/s → 1.1 KB/s。
        ctrl.on_update_bytes(generation, 1100, 11.3);
        {
            let view = ctrl.view.as_ref().unwrap();
            let bps = view.speed.speed_at(11.3);
            assert!((bps - 1150.0).abs() < 1e-6, "刷新点应发布平滑后的新值 1150 B/s：{bps}");
            assert_eq!(view.speed_text(11.3), "1.1 KB/s");
            assert_eq!(view.speed_text(11.6), "1.1 KB/s", "两次刷新之间显示值保持不变");
        }

        // 第二个文件失败：失败行留在列表里标红（警示色、不算满），不被移出；成功的第一行早已移出。
        ctrl.on_update_done(generation, 1, false);
        {
            let view = ctrl.view.as_ref().unwrap();
            assert!(view.rows[1].failed && view.rows[1].done);
            assert!(!view.rows[1].dismissed, "失败行不能悄悄移出下载列表");
            assert!(view.rows[0].dismissed, "成功行已移出下载列表");
            assert!((view.rows[1].fraction - 0.55).abs() < 1e-4, "失败行保留已下载比例（1100/2000）");
            assert_eq!(view.status_text(), "正在更新模组 · 2 / 2");
        }
        assert!(ctrl.accept_updated(generation), "当前这一轮的 ModUpdated 应被接受");
        {
            let view = ctrl.view.as_ref().unwrap();
            assert!(view.is_finishing(), "结果到达后进入完成停留");
            assert_eq!(view.status_text(), "更新完成 · 2 / 2");
            assert_eq!(view.badge_text(), "模组更新 · 2 / 2");
            assert_eq!(view.progress_k(), 2);
            assert!(view.rows[0].done && view.rows[1].done);
            assert!(view.rows[0].dismissed, "完成停留时成功行仍不在下载列表里");
            assert!(!view.rows[1].dismissed, "完成停留时失败行仍留在下载列表里");
            assert!(
                (view.overall_fraction() - 0.775).abs() < 1e-4,
                "总进度含移出的成功行与失败行已下载比例：(1 + 0.55) / 2，实际 {}",
                view.overall_fraction()
            );
        }
        let out = {
            let view = ctrl.view_mut().unwrap();
            h.frame(view, false, vec![]).1
        };
        assert_eq!(find_exact(&out.shapes, "更新完成 · 2 / 2").len(), 1);
        assert_eq!(find_exact(&out.shapes, "模组更新").len(), 1);
        let danger = bars(&out.shapes, theme::DANGER);
        assert_eq!(danger.len(), 1, "失败行应画成警示色进度条");
        // 列表里只剩失败行：浅红底卡片 + 警示描边 + 红字文件名 + 「失败」小标签 + 红底白叉圆点。
        let cards = row_cards(&out.shapes, WINDOW_W - 2.0 * WINDOW_PAD);
        assert_eq!(cards.len(), 1, "成功行已移出，完成停留时列表只剩失败行：{cards:?}");
        assert_eq!(cards[0].fill, theme::DANGER_TINT, "失败行应为 DANGER_TINT 浅红底");
        assert_eq!(
            cards[0].stroke.color,
            theme::hover_fill(theme::DANGER_TINT, theme::DANGER, 0.30),
            "失败行应带淡红描边"
        );
        let failed_name = text_shapes(&out.shapes)
            .into_iter()
            .find(|(text, _, _)| text == "lithium-0.15.jar")
            .expect("失败行文件名应画出");
        assert_eq!(failed_name.2, theme::DANGER, "失败行文件名用 DANGER 红");
        let failed_label = text_shapes(&out.shapes)
            .into_iter()
            .filter(|(text, _, _)| text == "失败")
            .collect::<Vec<_>>();
        assert_eq!(failed_label.len(), 1, "失败行应标「失败」：{failed_label:?}");
        assert_eq!(failed_label[0].2, theme::DANGER);
        assert!(cards[0].rect.contains_rect(failed_label[0].1));
        assert!(
            circle_shapes(&out.shapes).iter().any(|c| c.fill == theme::DANGER
                && (c.radius - 7.5).abs() < 0.01
                && cards[0].rect.contains(c.center)),
            "失败行应有红底白叉圆点"
        );
        assert!(
            find_text(&out.shapes, "sodium-2.0.0.jar").is_empty(),
            "成功更新完的模组已移出列表，不该再出现在完成停留里"
        );
        assert!(find_exact(&out.shapes, "完成").is_empty(), "更新阶段不再留「完成」行标签：成功的都移出了");
        // 更新完成停留时下载已经结束：底栏左侧不再画速度胶囊 / 速度图标 / 速度文字，按钮仍正常。
        assert!(find_exact(&out.shapes, "速度").is_empty(), "更新完成停留时不该再显示「速度」");
        assert!(
            texts(&out.shapes).iter().all(|(text, _)| !text.contains("B/s")),
            "更新完成停留时不该再显示速度数值：{:?}",
            texts(&out.shapes)
        );
        let inner = window_rect(h.screen).shrink(WINDOW_PAD);
        let close_btn = cancel_button_rect(window_rect(h.screen));
        let footer_left = egui::Rect::from_min_max(
            egui::pos2(inner.left(), inner.bottom() - FOOTER_H),
            egui::pos2(close_btn.left() - 8.0, inner.bottom()),
        );
        assert!(
            rect_shapes(&out.shapes).iter().all(|r| {
                !(r.fill == theme::CARD_HOVER
                    && (r.rect.height() - SPEED_H).abs() < 0.01
                    && r.rect.intersects(footer_left))
            }),
            "更新完成停留时底栏左侧不该画速度胶囊"
        );
        assert!(
            text_shapes(&out.shapes).iter().all(|(_, rect, _)| !footer_left.contains_rect(*rect)),
            "更新完成停留时底栏左侧应留空"
        );
        assert_eq!(
            count_paths(&out.shapes, theme::accent_strong(), 2),
            2,
            "更新完成停留时不该画速度小箭头（只剩头部循环箭头的两笔倒刺）"
        );
        // 完成态按钮换成薄荷实心「关闭」。
        assert!(find_exact(&out.shapes, "关闭").len() == 1);
        assert!(find_exact(&out.shapes, "取消").is_empty());
        assert!(
            rect_shapes(&out.shapes).iter().any(|r| {
                (r.rect.min - close_btn.min).length() < 0.6
                    && (r.rect.width() - CANCEL_W).abs() < 0.6
                    && (r.rect.height() - FOOTER_H).abs() < 0.6
                    && r.fill == theme::accent_fill()
            }),
            "完成停留时右下应为薄荷实心主按钮"
        );
        assert!(!token.is_cancelled(), "正常完成不该动取消令牌");
        assert!(!ctrl.accept_updated(generation), "同一条结果不该被收第二次");

        // 停留期内（0.70s）仍在展示，到期（0.77s）返回 Close，close() 后视图收起、代号前进，迟到消息不再生效
        h.now = 11.05 + 0.70;
        {
            let view = ctrl.view_mut().unwrap();
            let (action, out) = h.frame(view, false, vec![]);
            assert!(action.is_none(), "停留期内不该关闭：{action:?}");
            assert_eq!(find_exact(&out.shapes, "更新完成 · 2 / 2").len(), 1);
        }
        h.now = 11.05 + COMPLETION_HOLD_SECS as f64 + 0.02;
        {
            let view = ctrl.view_mut().unwrap();
            let (action, _) = h.frame(view, false, vec![]);
            assert_eq!(action, Some(TaskAction::Close));
        }
        ctrl.close();
        assert!(!ctrl.is_active());
        assert!(!ctrl.accept_updated(generation), "收起后迟到的结果不该再生效");
    }

    #[test]
    fn footer_buttons_follow_the_launcher_style_on_hover_and_completion() {
        let mut h = Harness::new();
        let mut view = TaskView::check(1, vec!["a.jar".into(), "b.jar".into()]);
        let window = window_rect(h.screen);
        let btn = cancel_button_rect(window);
        let button_shape = |shapes: &[egui::epaint::ClippedShape]| {
            rect_shapes(shapes)
                .into_iter()
                .find(|r| {
                    (r.rect.min - btn.min).length() < 0.6
                        && (r.rect.width() - CANCEL_W).abs() < 0.6
                        && (r.rect.height() - FOOTER_H).abs() < 0.6
                })
                .expect("底栏右侧应画出按钮底")
        };
        let _ = h.warm(&mut view, false);
        // 指针压到「取消」上并等悬停过渡走完：白底细边 → 浅薄荷底 + 薄荷描边 + accent_strong 字。
        let _ = h.frame(&mut view, false, vec![egui::Event::PointerMoved(btn.center())]);
        h.now += 0.4;
        let out = h
            .frame(&mut view, false, vec![egui::Event::PointerMoved(btn.center())])
            .1;
        let hovered = button_shape(&out.shapes);
        assert_eq!(hovered.fill, theme::accent_soft(), "次按钮悬停应转浅薄荷底");
        assert_eq!(hovered.stroke.color, theme::accent_fill(), "次按钮悬停描边应为薄荷绿");
        assert_eq!(hovered.corner_radius, egui::CornerRadius::same(theme::RADIUS_CONTROL));
        let ink = text_shapes(&out.shapes)
            .into_iter()
            .find(|(text, _, _)| text == "取消")
            .expect("取消文字应画出");
        assert_eq!(ink.2, theme::accent_strong(), "次按钮悬停文字应为 accent_strong");

        // 完成停留：按钮换成薄荷实心主按钮「关闭」，悬停时薄荷色加深到 accent_strong。
        view.finish();
        h.now += 0.1;
        let _ = h.frame(&mut view, false, vec![egui::Event::PointerMoved(btn.center())]);
        h.now += 0.4;
        let out = h
            .frame(&mut view, false, vec![egui::Event::PointerMoved(btn.center())])
            .1;
        let primary = button_shape(&out.shapes);
        assert_eq!(primary.fill, theme::accent_strong(), "主按钮悬停时薄荷色应加深");
        assert_eq!(primary.stroke, egui::Stroke::NONE);
        assert_eq!(find_exact(&out.shapes, "关闭").len(), 1);
        assert!(find_exact(&out.shapes, "取消").is_empty());
        let ink = text_shapes(&out.shapes)
            .into_iter()
            .find(|(text, _, _)| text == "关闭")
            .expect("关闭文字应画出");
        assert_eq!(ink.2, theme::accent_ink(), "主按钮文字应为 accent_ink");
        assert_eq!(find_exact(&out.shapes, "检查完成 · 2 / 2").len(), 1);
    }

    #[test]
    fn update_cancel_keeps_updates_untouched_and_stops_later_files() {
        let mut ctrl = TaskController::default();
        let files = vec![
            TaskFile {
                filename: "a-new.jar".into(),
                total_bytes: Some(100),
            },
            TaskFile {
                filename: "b-new.jar".into(),
                total_bytes: Some(100),
            },
        ];
        let (generation, token) = ctrl.begin_update(files);
        ctrl.on_update_file(generation, 0, "a-new.jar", Some(100));
        ctrl.on_update_bytes(generation, 40, 10.0);
        ctrl.on_update_bytes(generation, 60, 10.5);
        assert_eq!(ctrl.cancel(), CancelOutcome::Cancelled(TaskKind::Update));
        assert!(token.is_cancelled());
        assert!(!ctrl.is_active());
        // App 只在 accept_updated 为真时才会清空 state.updates / reload；
        // 取消后迟到的完成态不该被接受。
        assert!(!ctrl.accept_updated(generation));
        // 迟到的字节/完成消息也不该让已收起的视图复活
        ctrl.on_update_bytes(generation, 100, 11.0);
        ctrl.on_update_done(generation, 0, true);
        assert!(!ctrl.is_active());
        // 取消后重新发起一轮更新
        let (next_generation, _next_token) = ctrl.begin_update(vec![TaskFile {
            filename: "a-new.jar".into(),
            total_bytes: Some(100),
        }]);
        assert!(next_generation > generation);
        assert!(!ctrl.accept_updated(generation));
        assert!(ctrl.accept_updated(next_generation));
    }

    #[test]
    fn dismiss_during_completion_hold_does_not_cancel_anything() {
        let mut ctrl = TaskController::default();
        let (generation, token) = ctrl.begin_check(vec!["a.jar".into()]);
        assert!(ctrl.accept_updates(generation));
        assert!(ctrl.view.as_ref().is_some_and(|v| v.is_finishing()));
        assert_eq!(ctrl.cancel(), CancelOutcome::Dismissed);
        assert!(!token.is_cancelled(), "后台已经结束，收起完成态不该再置位令牌");
        assert!(!ctrl.is_active());
        assert!(!ctrl.accept_updates(generation));
    }

    #[test]
    fn stale_and_wrong_kind_messages_are_ignored() {
        let mut ctrl = TaskController::default();
        let (check_gen, _token) = ctrl.begin_check(vec!["a.jar".into()]);
        // 检查任务不认更新消息
        ctrl.on_update_file(check_gen, 0, "x.jar", Some(10));
        ctrl.on_update_bytes(check_gen, 5, 1.0);
        ctrl.on_update_done(check_gen, 0, true);
        {
            let view = ctrl.view.as_ref().unwrap();
            assert_eq!(view.rows[0].filename, "a.jar");
            assert_eq!(view.rows[0].fraction, 0.0);
            assert!(view.is_running());
        }
        assert!(!ctrl.accept_updated(check_gen), "检查任务不接受 ModUpdated");
        assert!(ctrl.view.as_ref().is_some_and(|v| v.is_running()));

        // 代号不对的进度被丢弃
        ctrl.on_scan_progress(check_gen + 1, &check_event(0, 1.0, true));
        assert_eq!(ctrl.view.as_ref().unwrap().rows[0].fraction, 0.0);
        ctrl.on_scan_progress(check_gen, &check_event(0, 0.25, false));
        assert!((ctrl.view.as_ref().unwrap().rows[0].fraction - 0.25).abs() < 1e-6);
        // 完成后再来的进度不再改动（完成态保持全满）
        assert!(ctrl.accept_updates(check_gen));
        ctrl.on_scan_progress(check_gen, &check_event(0, 0.3, false));
        assert_eq!(ctrl.view.as_ref().unwrap().rows[0].fraction, 1.0);
    }

    #[test]
    fn speed_formatting_covers_bytes_kilobytes_and_megabytes() {
        assert_eq!(format_speed(0.0), "0 B/s");
        assert_eq!(format_speed(-5.0), "0 B/s");
        assert_eq!(format_speed(f64::NAN), "0 B/s");
        assert_eq!(format_speed(f64::INFINITY), "0 B/s");
        assert_eq!(format_speed(0.4), "0 B/s");
        assert_eq!(format_speed(512.4), "512 B/s");
        assert_eq!(format_speed(1023.4), "1023 B/s");
        assert_eq!(format_speed(1024.0), "1.0 KB/s");
        assert_eq!(format_speed(1536.0), "1.5 KB/s");
        assert_eq!(format_speed(1024.0 * 1024.0), "1.00 MB/s");
        assert_eq!(format_speed(2.5 * 1024.0 * 1024.0), "2.50 MB/s");
        assert_eq!(format_speed(1024.0 * 1024.0 * 1024.0), "1.00 GB/s");
    }

    /// 抖动回调：每 0.05s 一次，字节增量交替大/小/0。同一刷新周期内（至少 10 次回调、多次
    /// 重绘）显示值必须完全不变；到刷新点才更新一次，新值 = 旧值×0.6 + 整窗平均×0.4，
    /// 不会被某一拍 0.05s 的瞬时尖峰带跑。
    #[test]
    fn speed_meter_publishes_on_a_fixed_cadence_with_a_windowed_average() {
        let pattern = [3000u64, 0, 600, 4200, 150, 0, 2800, 900, 0, 3600];
        let tick = |k: usize| 10.0 + 0.05 * k as f64;
        // 刷新点 = 首次到达「下一次允许发布时刻」的那一拍回调（实际回调不会恰好踩在边界上，
        // 由第一个越过边界的回调触发发布）。
        let k_first = (0usize..).find(|&k| tick(k) >= tick(0) + SPEED_FIRST_SECS).unwrap();
        assert_eq!(k_first, 6, "首窗 0.3s → 第 6 拍（10.30s）");
        let next_after_first = tick(k_first) + SPEED_REFRESH_SECS;
        let k_refresh = (k_first + 1..).find(|&k| tick(k) >= next_after_first).unwrap();
        assert!(k_refresh - k_first > 10, "一个刷新周期内至少 10 次回调：{}", k_refresh - k_first - 1);
        let next_after_second = tick(k_refresh) + SPEED_REFRESH_SECS;
        let k_refresh2 = (k_refresh + 1..).find(|&k| tick(k) >= next_after_second).unwrap();
        assert!(k_refresh2 - k_refresh > 10, "一个刷新周期内至少 10 次回调：{}", k_refresh2 - k_refresh - 1);
        // 刷新那一拍来一个 40 KB 的尖峰：瞬时 800 KB/s，但不该直接变成显示值。
        let delta = |k: usize| if k == k_refresh { 40_000 } else { pattern[k % pattern.len()] };

        let mut meter = SpeedMeter::default();
        let mut bytes = 0u64;
        // tick 0..k_first：首窗 0.3s 未到 → 读数一直是 0 B/s
        for k in 0..k_first {
            bytes += delta(k);
            meter.observe(bytes, tick(k));
            assert_eq!(meter.speed_at(tick(k)), 0.0, "首窗内不应发布读数（tick {k}）");
            assert_eq!(format_speed(meter.speed_at(tick(k))), "0 B/s");
        }
        // k_first（10.30）：首窗结束，第一次发布直接用窗口平均：前 7 次增量之和 / 0.30s
        bytes += delta(k_first);
        meter.observe(bytes, tick(k_first));
        let first = meter.speed_at(tick(k_first));
        let first_window: u64 = (0..=k_first).map(delta).sum();
        let first_elapsed = tick(k_first) - tick(0);
        assert!((first - first_window as f64 / first_elapsed).abs() < 1e-6, "首读应为窗口平均：{first}");
        let first_text = format_speed(first);
        assert_ne!(first_text, "0 B/s", "首窗结束就应亮出真实速度");
        assert_eq!(first_text, "35.0 KB/s", "前 7 拍共 10750 字节 / 0.3s ≈ 35833 B/s");

        // 下一个刷新点在 0.8s 后（k_refresh）。此前 k_first+1..k_refresh 这至少 10 次回调期间，
        // 无论字节怎么抖、在什么时刻重绘，字符串都必须一模一样。
        for k in k_first + 1..k_refresh {
            bytes += delta(k);
            meter.observe(bytes, tick(k));
            assert_eq!(meter.speed_at(tick(k)), first, "刷新点之前显示值不应变化（tick {k}）");
            assert_eq!(format_speed(meter.speed_at(tick(k))), first_text, "刷新点之前速度字符串不应变化（tick {k}）");
            assert_eq!(format_speed(meter.speed_at(tick(k) + 0.02)), first_text, "两次回调之间的重绘也不变（tick {k}）");
        }
        // k_refresh：窗口新增字节 / 实际经过时间 = 整窗平均；
        // 与上一次显示值平滑：first×0.6 + 整窗平均×0.4
        bytes += delta(k_refresh);
        meter.observe(bytes, tick(k_refresh));
        let second = meter.speed_at(tick(k_refresh));
        let window_added: u64 = (k_first + 1..=k_refresh).map(delta).sum();
        let window_avg = window_added as f64 / (tick(k_refresh) - tick(k_first));
        let expected = first * (1.0 - SPEED_SMOOTHING) + window_avg * SPEED_SMOOTHING;
        assert!((second - expected).abs() < 1e-6, "刷新点只发布一次平滑后的窗口平均：{second} vs {expected}");
        assert!((second - first).abs() > 1000.0, "到刷新点应换成新的窗口平均：{second} vs {first}");
        let instant_peak = delta(k_refresh) as f64 / 0.05;
        assert!(second < instant_peak * 0.25, "显示值不应被瞬时尖峰带跑：{second} vs {instant_peak}");

        // 之后又是整整一个周期（k_refresh+1..k_refresh2，至少 10 次回调）不变，k_refresh2 才再刷新一次。
        let second_text = format_speed(second);
        for k in k_refresh + 1..k_refresh2 {
            bytes += delta(k);
            meter.observe(bytes, tick(k));
            assert_eq!(format_speed(meter.speed_at(tick(k))), second_text, "第二个周期内字符串保持稳定（tick {k}）");
        }
        bytes += delta(k_refresh2);
        meter.observe(bytes, tick(k_refresh2));
        let third = meter.speed_at(tick(k_refresh2));
        let third_added: u64 = (k_refresh + 1..=k_refresh2).map(delta).sum();
        let third_expected = second * (1.0 - SPEED_SMOOTHING)
            + (third_added as f64 / (tick(k_refresh2) - tick(k_refresh))) * SPEED_SMOOTHING;
        assert!((third - third_expected).abs() < 1e-6, "第三次刷新同样按整窗平均平滑：{third} vs {third_expected}");
        assert!((third - second).abs() > 100.0, "第三次刷新应是新的窗口平均：{third} vs {second}");

        // 停顿：0.9s 内仍保留已发布值，超过后归 0 B/s 并保持（只归零一次）
        let last = tick(k_refresh2);
        assert_eq!(meter.speed_at(last + 0.85), third, "停顿不足 0.9s 仍保留已发布速度");
        assert_eq!(meter.speed_at(last + 0.91), 0.0, "超过 0.9s 没有新字节 → 0");
        assert_eq!(format_speed(meter.speed_at(last + 0.91)), "0 B/s");
        assert_eq!(format_speed(meter.speed_at(last + 5.0)), "0 B/s", "归零后保持 0 B/s");
    }

    /// 首个读数在首窗（0.3s）后立即给出、之前保持 0 B/s；停顿归零后重新收到字节按首窗尽快
    /// 重新测速（不拿已归零的旧值平滑）。
    #[test]
    fn speed_meter_first_reading_arrives_within_the_first_window_and_recovers_after_a_stall() {
        let mut meter = SpeedMeter::default();
        let mut bytes = 50u64;
        meter.observe(bytes, 10.0);
        assert_eq!(format_speed(meter.speed_at(10.0)), "0 B/s", "刚开始不足首窗显示 0 B/s");
        assert_eq!(meter.speed_at(10.29), 0.0, "首窗 0.3s 未到：还没测出速度");
        for i in 1..=5 {
            bytes += 50;
            meter.observe(bytes, 10.0 + 0.05 * i as f64); // 10.05..10.25
        }
        assert_eq!(meter.speed_at(10.25), 0.0, "不足 0.3s 不发布首读");
        assert_eq!(format_speed(meter.speed_at(10.25)), "0 B/s");
        // 10.30：共 350 字节 / 0.30s → 首读直接用窗口平均
        bytes += 50;
        meter.observe(bytes, 10.30);
        let first = meter.speed_at(10.30);
        assert!((first - 350.0 / 0.30).abs() < 1e-6, "首窗直接用窗口平均：{first}");
        assert!((first - 1166.6667).abs() < 1e-3);
        assert_ne!(format_speed(first), "0 B/s", "开始收到字节约 0.3s 后就应亮出真实速度");
        assert_eq!(format_speed(first), "1.1 KB/s");
        // 之后每 0.1s 100 字节 = 1000 B/s 的稳态：10.40..11.00 都在同一周期内，显示不变
        for i in 1..=7 {
            bytes += 100;
            let t = 10.30 + 0.10 * i as f64;
            meter.observe(bytes, t);
            assert_eq!(format_speed(meter.speed_at(t)), format_speed(first), "刷新点之前显示值不变（{t:.2}s）");
        }
        assert_eq!(meter.speed_at(11.09), first);
        // 刷新点 = 10.30 + 0.8s：窗口 10.30→刷新点 共新增 800 字节 → 1000 B/s；
        // 平滑：first×0.6 + 1000×0.4 = 700 + 400 = 1100 B/s
        let refresh = 10.30 + SPEED_REFRESH_SECS;
        assert!((refresh - 11.10).abs() < 1e-9);
        bytes += 100;
        meter.observe(bytes, refresh);
        let second = meter.speed_at(refresh);
        let expected = first * (1.0 - SPEED_SMOOTHING) + 1000.0 * SPEED_SMOOTHING;
        assert!((expected - 1100.0).abs() < 1e-6);
        assert!((second - expected).abs() < 1e-6, "{second} vs {expected}");
        assert_eq!(format_speed(second), "1.1 KB/s");
        // 停顿：0.9s 内保留；超过后归 0 并保持
        assert_eq!(meter.speed_at(refresh + 0.85), second, "停顿不足 0.9s 仍保留已发布速度");
        assert_eq!(meter.speed_at(refresh + 0.91), 0.0, "停住超过 0.9s 没有新字节 → 0");
        assert_eq!(format_speed(meter.speed_at(refresh + 0.91)), "0 B/s");
        assert_eq!(format_speed(meter.speed_at(12.5)), "0 B/s", "归零后保持");
        assert_eq!(format_speed(meter.speed_at(13.0)), "0 B/s");
        // 暂停后恢复：15.0s 又收到字节 → 视为重新起测（首窗 0.3s，不拿旧值平滑）
        bytes += 200;
        meter.observe(bytes, 15.0);
        assert_eq!(meter.speed_at(15.0), 0.0, "重新起测：首窗未到前是 0");
        bytes += 100;
        meter.observe(bytes, 15.15);
        assert_eq!(meter.speed_at(15.29), 0.0);
        bytes += 100;
        let resume_refresh = 15.0 + SPEED_FIRST_SECS;
        meter.observe(bytes, resume_refresh);
        let resumed = meter.speed_at(resume_refresh);
        assert!((resumed - 400.0 / 0.30).abs() < 1e-6, "恢复后首窗直接用窗口平均：{resumed}");
        assert_ne!(format_speed(resumed), "0 B/s", "暂停后恢复应尽快重新亮出速度");
    }

    /// 跨文件：总字节连续（旧文件字节并入基数）、刷新节奏与当前窗口不重置；负时间/NaN/
    /// 时间倒退/重复回调等边界安全。
    #[test]
    fn speed_meter_keeps_total_and_cadence_across_files_and_restarts_windows_safely() {
        let mut meter = SpeedMeter::default();
        assert_eq!(meter.speed_at(-1.0), 0.0);
        assert_eq!(meter.speed_at(f64::NAN), 0.0);
        assert_eq!(meter.speed_at(f64::INFINITY), 0.0);
        meter.observe(100, f64::NAN);
        assert_eq!(meter.speed_at(1.0), 0.0, "非有限时刻的样本应被忽略");

        meter.observe(100, 1.0); // 首次收到字节：窗口从 1.0 起，首窗 0.3s
        assert_eq!(meter.speed_at(1.0), 0.0, "只有一个样本时还不知道速度");
        assert_eq!(meter.speed_at(1.29), 0.0);
        meter.observe(300, 1.5); // 首窗：300 字节 / 0.5s = 600 B/s
        assert!((meter.speed_at(1.5) - 600.0).abs() < 1e-6, "{}", meter.speed_at(1.5));
        // 换文件：总字节保持 300，刷新节奏 / 当前窗口 / 已发布显示值都不重置
        meter.end_file();
        meter.begin_file();
        assert_eq!(meter.speed_at(1.6), 600.0, "换文件不打断显示节奏");
        // 新文件走到 400 字节（总 700），刷新点在 1.5 + 0.8 = 2.3s：
        // 窗口 1.5→2.3 新增 700 − 300 = 400 字节 → 窗口平均 500 B/s；
        // 平滑：600×0.6 + 500×0.4 = 560 B/s
        meter.observe(400, 2.3);
        assert!((meter.speed_at(2.3) - 560.0).abs() < 1e-6, "跨文件速度应延续并平滑到 560 B/s：{}", meter.speed_at(2.3));
        assert_eq!(format_speed(meter.speed_at(2.3)), "560 B/s");
        // 停顿：0.9s 内保留；超过后归零并保持；同一时刻的重复回调不产生无穷大速度
        assert_eq!(meter.speed_at(2.3 + 0.85), 560.0);
        assert_eq!(meter.speed_at(2.3 + 0.91), 0.0, "停住太久应归零");
        assert_eq!(meter.speed_at(9.0), 0.0, "归零后保持 0 B/s");
        meter.observe(400, 9.0); // 同一时刻、同一字节数的重复回调：无新增，不发布
        assert_eq!(meter.speed_at(9.0), 0.0);
        assert!(meter.speed_at(9.0).is_finite());

        // 时间倒退的异常样本：不 panic、不发布、不把「最近增长时刻」往回拨
        let mut odd = SpeedMeter::default();
        odd.observe(100, 5.0);
        odd.observe(150, 4.0);
        assert_eq!(odd.speed_at(5.0), 0.0, "时间没走到首窗就不发布");
        odd.observe(150, 5.0);
        assert!(odd.speed_at(5.0).is_finite());
    }

    /// 渲染层：Download 运行中，同一刷新周期内多帧重绘 + 多批字节回调，底栏画出的速度文字
    /// 始终只有一个稳定字符串、胶囊宽度不抖；到了刷新点才换成新值；进入 finishing 后胶囊
    /// 与速度文字消失。（Update 阶段共用同一个 SpeedMeter 与底栏。）
    #[test]
    fn speed_capsule_holds_one_stable_string_between_refreshes_while_bytes_keep_arriving() {
        let mut h = Harness::new();
        let mut ctrl = TaskController::default();
        let (generation, _token) = ctrl.begin_download(vec![TaskFile {
            filename: "[钠]sodium.jar".into(),
            total_bytes: Some(1_000_000),
        }]);
        assert!(ctrl.on_update_file(generation, 0, "[钠]sodium.jar", Some(1_000_000)));
        ctrl.view_mut().unwrap().minimized = false;

        // 每 0.05s 一拍、字节增量抖动（大/小/0 交替）；tick 6 必须非零（刷新点要有新字节才发布）。
        let pattern = [2000u64, 0, 5000, 1000, 0, 3000, 500, 1500, 0, 2500];
        let tick = |k: usize| 10.0 + 0.05 * k as f64;
        // 首窗 0.3s → 第 6 拍（10.30s）发布首读；之后第一个越过「上一刷新点 + 0.8s」的回调发布新值。
        let k_first = (0usize..).find(|&k| tick(k) >= tick(0) + SPEED_FIRST_SECS).unwrap();
        assert_eq!(k_first, 6);
        let k_refresh = (k_first + 1..).find(|&k| tick(k) >= tick(k_first) + SPEED_REFRESH_SECS).unwrap();
        assert!(k_refresh - k_first > 10, "周期内至少 10 次回调：{}", k_refresh - k_first - 1);
        assert_ne!(pattern[k_first % pattern.len()], 0, "首读那一拍必须有新字节");
        assert_ne!(pattern[k_refresh % pattern.len()], 0, "刷新那一拍必须有新字节");

        let mut bytes = 0u64;
        // 喂一批字节、把时钟拨到 t（+extra 秒只拨时钟不喂字节，模拟同一周期的重绘），
        // 连画两帧（第二帧是真正出图形的那帧），返回底栏画出的所有速度文字 + 速度胶囊宽度。
        let mut tick_and_draw = |k: usize, extra_secs: f64, ctrl: &mut TaskController, h: &mut Harness| -> (Vec<String>, f32) {
            let t = tick(k);
            if extra_secs == 0.0 {
                bytes += pattern[k % pattern.len()];
                assert!(ctrl.on_update_bytes(generation, bytes, t), "字节回调应落到当前任务上（tick {k}）");
            }
            h.now = t + extra_secs;
            let view = ctrl.view_mut().unwrap();
            let out = h.warm(view, false);
            let all = texts(&out.shapes);
            let drawn: Vec<String> = all
                .iter()
                .map(|(text, _)| text.clone())
                .filter(|text| text.ends_with("B/s") || text.ends_with("KB/s") || text.ends_with("MB/s") || text.ends_with("GB/s"))
                .collect();
            let value_rect = all.iter().find(|(text, _)| text.ends_with("/s")).map(|(_, rect)| *rect);
            let capsule_width = value_rect
                .and_then(|vr| {
                    rect_shapes(&out.shapes)
                        .into_iter()
                        .find(|r| {
                            r.fill == theme::CARD_HOVER
                                && (r.rect.height() - SPEED_H).abs() < 0.01
                                && r.rect.contains_rect(vr)
                        })
                        .map(|r| r.rect.width())
                })
                .unwrap_or(-1.0);
            (drawn, capsule_width)
        };

        // tick 0..k_first（10.00..10.25）：首窗未到 → 每帧都只有「0 B/s」这一个读数，胶囊宽度恒定
        let mut zero_width = -1.0f32;
        for k in 0..k_first {
            let (drawn, width) = tick_and_draw(k, 0.0, &mut ctrl, &mut h);
            assert_eq!(drawn, vec!["0 B/s".to_string()], "首窗内底栏只画「0 B/s」（tick {k}）");
            if zero_width < 0.0 {
                zero_width = width;
            }
            assert!(width > 0.0 && (width - zero_width).abs() < 0.01, "首窗内胶囊宽度不抖（tick {k}）");
        }
        // k_first（10.30）：首窗到 → 首读 = 前 7 拍字节之和 / 实际经过的 0.30s
        let first_bytes: u64 = (0..=k_first).map(|k| pattern[k % pattern.len()]).sum();
        assert_eq!(first_bytes, 11500);
        let expected_first = format_speed(first_bytes as f64 / (tick(k_first) - tick(0)));
        assert_eq!(expected_first, "37.4 KB/s", "前 7 拍共 11500 字节 / 0.3s ≈ 38333 B/s");
        let (drawn, first_width) = tick_and_draw(k_first, 0.0, &mut ctrl, &mut h);
        assert_eq!(drawn, vec![expected_first.clone()], "首窗结束应亮出真实速度，且只画一个读数");
        assert!(first_width > 0.0, "速度读数应装在胶囊里");
        assert_eq!(ctrl.view.as_ref().unwrap().speed_text(tick(k_first)), expected_first);

        // k_first+1..k_refresh：至少 10 次字节回调、每个时刻画两帧（原时刻 + 0.02s 的重绘），
        // 期间底栏只能出现同一个字符串，胶囊宽度与首读帧完全一致。
        let mut frames_in_window = 0usize;
        for k in k_first + 1..k_refresh {
            for extra in [0.0, 0.02] {
                let (drawn, width) = tick_and_draw(k, extra, &mut ctrl, &mut h);
                assert_eq!(
                    drawn,
                    vec![expected_first.clone()],
                    "同一刷新周期内重绘只能画出一个稳定速度（tick {k}, +{extra}s）：{drawn:?}"
                );
                assert!((width - first_width).abs() < 0.01, "周期内胶囊宽度不应变化（tick {k}）：{width} vs {first_width}");
                frames_in_window += 1;
            }
        }
        assert!(frames_in_window >= 20, "周期内至少画了 20 帧：{frames_in_window}");

        // k_refresh：刷新点 → 新值 = 首读×0.6 + 整窗平均×0.4（整窗 = 上一次刷新点到这一拍的真实新增字节 / 实际经过时间）
        let second_bytes: u64 = (k_first + 1..=k_refresh).map(|k| pattern[k % pattern.len()]).sum();
        let window_avg = second_bytes as f64 / (tick(k_refresh) - tick(k_first));
        let expected_second = format_speed(
            (first_bytes as f64 / (tick(k_first) - tick(0))) * (1.0 - SPEED_SMOOTHING) + window_avg * SPEED_SMOOTHING,
        );
        assert_eq!(expected_second, "35.1 KB/s", "38333×0.6 + 整窗平均×0.4 ≈ 35941 B/s");
        assert_ne!(expected_second, expected_first);
        let (drawn, refreshed_width) = tick_and_draw(k_refresh, 0.0, &mut ctrl, &mut h);
        assert_eq!(drawn, vec![expected_second.clone()], "刷新后底栏只换成这一个新值");
        assert!(refreshed_width > 0.0);
        assert_eq!(ctrl.view.as_ref().unwrap().speed_text(tick(k_refresh)), expected_second);
        // 刷新后的下一个周期内又稳定在新值上（再喂 5 拍字节、每拍画两帧，含 +0.02s 的重绘）
        for k in k_refresh + 1..k_refresh + 6 {
            for extra in [0.0, 0.02] {
                let (drawn, width) = tick_and_draw(k, extra, &mut ctrl, &mut h);
                assert_eq!(drawn, vec![expected_second.clone()], "新周期内保持新值（tick {k}, +{extra}s）");
                assert!((width - refreshed_width).abs() < 0.01, "新周期内胶囊宽度不抖（tick {k}）");
            }
        }

        // 全部完成 → finishing：底栏不再画速度胶囊 / 速度文字
        assert!(ctrl.on_update_done(generation, 0, true));
        assert!(ctrl.accept_downloaded(generation));
        {
            let view = ctrl.view_mut().unwrap();
            assert!(view.is_finishing());
            h.now = tick(k_refresh) + 0.30;
            let out = h.warm(view, false);
            assert!(
                texts(&out.shapes).iter().all(|(text, _)| !text.contains("/s")),
                "完成停留时不该再画速度文字：{:?}",
                texts(&out.shapes).into_iter().map(|(t, _)| t).filter(|t| t.contains("/s")).collect::<Vec<_>>()
            );
            assert!(find_exact(&out.shapes, "速度").is_empty(), "完成停留时不该再画「速度」标签");
        }
    }

    #[test]
    fn many_files_stay_in_a_fixed_height_window_and_scroll_to_the_active_row() {
        let names: Vec<String> = (0..34).map(|i| format!("mod-{i:02}-fabric-26.3.jar")).collect();
        let mut view = TaskView::check(7, names.clone());
        for i in 0..8 {
            view.apply_check_progress(&check_event(i, 1.0, true));
        }
        view.apply_check_progress(&check_event(8, 0.4, false));
        assert_eq!(view.status_text(), "正在检查更新 · 9 / 34");
        assert_eq!(view.badge_text(), "模组更新检查 · 9 / 34");

        let mut h = Harness::new();
        let _ = h.warm(&mut view, false);
        let mut out = h.frame(&mut view, false, vec![]).1;
        // 滚动请求可能还要一帧才落位（animated=false 时是瞬时的）
        for _ in 0..4 {
            let active = find_text(&out.shapes, "mod-08-fabric-26.3.jar");
            let window = window_rect(h.screen);
            if active.len() == 1 && window.contains_rect(active[0]) {
                break;
            }
            out = h.frame(&mut view, false, vec![]).1;
        }

        let window = window_rect(h.screen);
        let card = find_card(&out.shapes, WINDOW_W, WINDOW_H).expect("窗口底框应保持固定尺寸");
        assert_eq!(card.height(), WINDOW_H, "34 个模组时窗口高度仍固定");
        let all = texts(&out.shapes);
        for name in &names {
            assert!(all.iter().any(|(text, _)| text == name), "{name} 应已布局在可滚动列表里");
        }
        let active = find_text(&out.shapes, "mod-08-fabric-26.3.jar");
        assert_eq!(active.len(), 1);
        assert!(
            window.contains_rect(active[0]),
            "活动行 {:?} 应自动滚进可见区域 {window:?}",
            active[0]
        );
        let first = find_text(&out.shapes, "mod-00-fabric-26.3.jar");
        assert_eq!(first.len(), 1);
        assert!(
            !window.contains_rect(first[0]),
            "列表应已向下滚动，第一行 {:?} 不该还占着可见区",
            first[0]
        );
        // 全部 34 行都画了进度条轨道
        assert_eq!(bars(&out.shapes, theme::TRACK).len(), 34);
        // 活动行（第 9 行）卡片是浅薄荷底，并已随自动滚动落在列表视口里。
        let cards = row_cards(&out.shapes, WINDOW_W - 2.0 * WINDOW_PAD);
        assert_eq!(cards.len(), 34, "34 张行卡片都应布局在可滚动列表里");
        let active_card = cards
            .iter()
            .find(|c| c.rect.contains_rect(active[0]))
            .expect("活动行文件名应落在自己的行卡片内");
        assert_eq!(active_card.fill, theme::accent_soft(), "活动行应为浅薄荷底");
        assert!(
            list_rect(window).contains_rect(active[0]),
            "活动行应自动滚进列表视口 {:?}，实际 {:?}",
            list_rect(window),
            active[0]
        );
    }

    #[test]
    fn minimize_icon_is_a_downward_chevron_with_hover_feedback() {
        let mut h = Harness::new();
        let mut view = TaskView::check(1, vec!["a.jar".into(), "b.jar".into()]);
        let window = window_rect(h.screen);
        let min_btn = minimize_button_rect(window);
        assert_eq!((min_btn.width(), min_btn.height()), (32.0, 32.0), "最小化热区仍是 32×32");
        let _ = h.warm(&mut view, false);
        let out = h.frame(&mut view, false, vec![]).1;

        // 静止：TEXT_WEAK 的向下折角箭头（V 形两笔斜线，开口朝上、尖端朝下），不是文字、不是旧横线。
        let _ = collapse_chevron(&out.shapes, window, theme::TEXT_WEAK);
        assert!(find_exact(&out.shapes, "—").is_empty(), "不能再用裸「—」字符");
        assert!(find_text(&out.shapes, "▼").is_empty() && find_text(&out.shapes, "⌄").is_empty(), "不能用字体字符/emoji 代替自绘箭头");
        assert!(
            rect_shapes(&out.shapes).iter().all(|r| !(r.rect.contains(min_btn.center()) && r.fill == theme::TEXT_WEAK)),
            "静止时最小化键里不该有文字色填充块（旧横线）"
        );

        // 悬停：指针压到按钮中心、等过渡走完 → 箭头变正文色 TEXT，32×32 热区浮出 CARD_HOVER 圆角底，手型光标。
        let _ = h.frame(&mut view, false, vec![egui::Event::PointerMoved(min_btn.center())]);
        h.now += 0.4;
        let out = h
            .frame(&mut view, false, vec![egui::Event::PointerMoved(min_btn.center())])
            .1;
        let _ = collapse_chevron(&out.shapes, window, theme::TEXT);
        assert!(paths(&out.shapes, theme::TEXT_WEAK, 3).is_empty(), "悬停后箭头不再是 TEXT_WEAK");
        let hover_bg = rect_shapes(&out.shapes)
            .into_iter()
            .find(|r| {
                (r.rect.min - min_btn.min).length() < 0.6
                    && (r.rect.width() - 32.0).abs() < 0.6
                    && (r.rect.height() - 32.0).abs() < 0.6
                    && r.fill == theme::CARD_HOVER
            })
            .expect("悬停时 32×32 最小化键应浮出 CARD_HOVER 圆角底");
        assert_eq!(hover_bg.corner_radius, egui::CornerRadius::same(theme::RADIUS_CONTROL));
        assert_eq!(
            out.platform_output.cursor_icon,
            egui::CursorIcon::PointingHand,
            "悬停在向下箭头上应显示手型光标"
        );

        // 悬停状态下点击仍然最小化到左下角徽标（行为不变），徽标仍在左栏内。
        let _ = h.click(&mut view, false, min_btn.center());
        assert!(view.minimized, "点向下折角箭头仍应最小化到左下角徽标");
        let _ = h.frame(&mut view, false, vec![]);
        let out = h.frame(&mut view, false, vec![]).1;
        assert!(find_card(&out.shapes, WINDOW_W, WINDOW_H).is_none(), "最小化后大窗口不再绘制");
        let badge = badge_rect(h.screen, h.nav_width);
        assert!(find_card(&out.shapes, badge.width(), BADGE_H).is_some(), "左下角徽标出现");
        assert!(find_exact(&out.shapes, "模组更新检查").len() == 1, "徽标第一行是标题");
        assert!(find_exact(&out.shapes, "1 / 2").len() == 1, "徽标第二行是进度");
        // 点徽标恢复大窗口：向下折角箭头回到右上角（指针已离开最小化键，等悬停过渡回落成 TEXT_WEAK）。
        let _ = h.click(&mut view, false, badge.center());
        assert!(!view.minimized, "点徽标应恢复大窗口");
        let away = egui::pos2(450.0, 310.0);
        let _ = h.frame(&mut view, false, vec![egui::Event::PointerMoved(away)]);
        h.now += 0.5;
        let _ = h.frame(&mut view, false, vec![egui::Event::PointerMoved(away)]);
        let out = h.frame(&mut view, false, vec![egui::Event::PointerMoved(away)]).1;
        let _ = collapse_chevron(&out.shapes, window, theme::TEXT_WEAK);
        // 再点一次最小化键位置仍可收起。
        let _ = h.click(&mut view, false, min_btn.center());
        assert!(view.minimized, "恢复后再次点向下折角箭头仍可再收起");
    }

    #[test]
    fn updated_mods_leave_the_download_list_as_soon_as_they_finish() {
        let mut h = Harness::new();
        let mut ctrl = TaskController::default();
        let files = vec![
            TaskFile {
                filename: "alpha-new.jar".into(),
                total_bytes: Some(1000),
            },
            TaskFile {
                filename: "beta-new.jar".into(),
                total_bytes: Some(1000),
            },
            TaskFile {
                filename: "gamma-new.jar".into(),
                total_bytes: Some(1000),
            },
        ];
        let (generation, _token) = ctrl.begin_update(files);
        let inner_w = WINDOW_W - 2.0 * WINDOW_PAD;

        // 第 1 个文件：开始 → 下载到 40% → 成功。成功后应立刻移出下载列表。
        ctrl.on_update_file(generation, 0, "alpha-new.jar", Some(1000));
        ctrl.on_update_bytes(generation, 400, 10.0);
        ctrl.on_update_bytes(generation, 1000, 10.5);
        ctrl.on_update_done(generation, 0, true);
        {
            let view = ctrl.view.as_ref().unwrap();
            assert!(view.rows[0].dismissed, "第 1 个文件成功后应标记为已移出下载列表");
            assert!(!view.rows[1].dismissed && !view.rows[2].dismissed, "还没更新的行仍留在列表里");
            assert_eq!(view.active, 1, "活动行推进到第 2 个文件");
            assert_eq!(view.status_text(), "正在更新模组 · 2 / 3", "状态行序号按原始索引继续：完成第 1 个后是 2 / 3");
            assert_eq!(view.badge_progress_text(), "2 / 3");
            assert_eq!(view.progress_k(), 2);
            assert!(
                (view.overall_fraction() - 1.0 / 3.0).abs() < 1e-4,
                "总进度含已移出的成功行：(1 + 0 + 0) / 3，实际 {}",
                view.overall_fraction()
            );
            assert_eq!(view.rows.len(), 3, "后台索引不变：rows 仍是 3 行");
        }
        let out = h.warm(ctrl.view_mut().unwrap(), false);
        let all = texts(&out.shapes);
        assert!(
            all.iter().all(|(t, _)| t != "alpha-new.jar"),
            "成功更新的第 1 行文件名不该再出现在窗口里：{all:?}"
        );
        assert_eq!(find_text(&out.shapes, "beta-new.jar").len(), 1, "第 2 行仍在列表里");
        assert_eq!(find_text(&out.shapes, "gamma-new.jar").len(), 1, "第 3 行仍在列表里");
        assert!(find_exact(&out.shapes, "完成").is_empty(), "更新阶段成功行直接移出，不留「完成」标签");
        let cards = row_cards(&out.shapes, inner_w);
        assert_eq!(cards.len(), 2, "3 行里移出 1 行后只剩 2 张行卡片：{cards:?}");
        assert_eq!(cards[0].fill, theme::accent_soft(), "新的活动行（第 2 个文件）用浅薄荷底强调");
        assert_eq!(cards[1].fill, theme::CARD_HOVER, "还没开始的第 3 行用浅灰蓝底");
        assert!(cards[0].rect.contains_rect(find_text(&out.shapes, "beta-new.jar")[0]));
        assert!(cards[1].rect.contains_rect(find_text(&out.shapes, "gamma-new.jar")[0]));
        assert_eq!(find_exact(&out.shapes, "等待").len(), 1, "第 3 行仍是「等待」");
        assert_eq!(find_exact(&out.shapes, "正在更新模组 · 2 / 3").len(), 1, "状态仍是「正在更新模组 · 2 / 3」");
        assert_eq!(bars(&out.shapes, theme::TRACK).len(), 2, "轨道只剩可见的两行");
        assert!(find_card(&out.shapes, WINDOW_W, WINDOW_H).is_some(), "窗口尺寸不变");

        // 第 2 个文件：开始 → 下载到 60% → 成功；只剩第 3 行。
        ctrl.on_update_file(generation, 1, "beta-new.jar", Some(1000));
        ctrl.on_update_bytes(generation, 600, 11.0);
        {
            let out = h.frame(ctrl.view_mut().unwrap(), false, vec![]).1;
            let cards = row_cards(&out.shapes, inner_w);
            assert_eq!(cards.len(), 2, "第 2 个文件下载中：第 2、3 两行可见");
            let tracks = bars(&out.shapes, theme::TRACK);
            let fills = bars(&out.shapes, theme::accent_fill());
            assert_eq!(tracks.len(), 2);
            assert_eq!(fills.len(), 1, "只有正在下载的第 2 行有填充");
            assert!((fills[0].width() / tracks[0].width() - 0.6).abs() < 0.01, "第 2 行 600/1000 应画 60%");
            assert!(cards[0].rect.contains_rect(tracks[0]));
            assert_eq!(find_exact(&out.shapes, "60%").len(), 1);
        }
        ctrl.on_update_bytes(generation, 1000, 11.5);
        ctrl.on_update_done(generation, 1, true);
        {
            let view = ctrl.view.as_ref().unwrap();
            assert!(view.rows[0].dismissed && view.rows[1].dismissed);
            assert!(!view.rows[2].dismissed);
            assert_eq!(view.active, 2, "活动行推进到第 3 个文件");
            assert_eq!(view.status_text(), "正在更新模组 · 3 / 3");
            assert_eq!(view.badge_progress_text(), "3 / 3");
            assert!(
                (view.overall_fraction() - 2.0 / 3.0).abs() < 1e-4,
                "总进度含两行已移出的成功行：(1 + 1 + 0) / 3，实际 {}",
                view.overall_fraction()
            );
        }
        let out = h.frame(ctrl.view_mut().unwrap(), false, vec![]).1;
        let all = texts(&out.shapes);
        assert!(
            all.iter().all(|(t, _)| t != "alpha-new.jar" && t != "beta-new.jar"),
            "前两行都已移出：{all:?}"
        );
        assert_eq!(find_text(&out.shapes, "gamma-new.jar").len(), 1, "只剩第 3 行");
        let cards = row_cards(&out.shapes, inner_w);
        assert_eq!(cards.len(), 1, "只剩 1 张行卡片：{cards:?}");
        assert_eq!(cards[0].fill, theme::accent_soft());
        assert_eq!(bars(&out.shapes, theme::TRACK).len(), 1);
        assert_eq!(find_exact(&out.shapes, "正在更新模组 · 3 / 3").len(), 1);
        assert_eq!(find_exact(&out.shapes, "0%").len(), 1, "第 3 行成为活动行、还没收到字节，显示 0%");

        // 第 3 个文件：开始 → 下载一半 → 成功；列表清空（全满完成态见 finish）。
        ctrl.on_update_file(generation, 2, "gamma-new.jar", Some(1000));
        ctrl.on_update_bytes(generation, 500, 12.0);
        ctrl.on_update_done(generation, 2, true);
        {
            let view = ctrl.view.as_ref().unwrap();
            assert!(view.rows.iter().all(|row| row.dismissed), "三个文件都成功后全部移出下载列表");
            assert_eq!(view.active, 2, "全部成功后活动行停在最后一行");
            assert_eq!(view.status_text(), "正在更新模组 · 3 / 3", "完成第 3 个后状态仍是 3 / 3");
            assert_eq!(view.badge_progress_text(), "3 / 3");
            assert!((view.overall_fraction() - 1.0).abs() < 1e-4, "总进度含隐藏行 = 1.0");
            assert_eq!(view.progress_k(), 3);
        }
        let out = h.frame(ctrl.view_mut().unwrap(), false, vec![]).1;
        assert!(find_card(&out.shapes, WINDOW_W, WINDOW_H).is_some(), "列表清空后窗口仍在（等后台收尾）");
        assert!(row_cards(&out.shapes, inner_w).is_empty(), "全部成功并移出后列表里不再有行卡片");
        assert!(bars(&out.shapes, theme::TRACK).is_empty(), "列表里不再有进度条轨道");
        let all = texts(&out.shapes);
        for name in ["alpha-new.jar", "beta-new.jar", "gamma-new.jar"] {
            assert!(all.iter().all(|(t, _)| t != name), "{name} 不该还留在下载列表里：{all:?}");
        }
        assert!(find_exact(&out.shapes, "完成").is_empty());
        assert_eq!(find_exact(&out.shapes, "正在更新模组 · 3 / 3").len(), 1);

        // 后台收尾：进入完成停留，状态「更新完成 · 3 / 3」，列表为空，徽标进度文本 3 / 3，停留 0.75s 后关闭。
        assert!(ctrl.accept_updated(generation), "ModUpdated 结果被接受");
        {
            let view = ctrl.view.as_ref().unwrap();
            assert!(view.is_finishing());
            assert!(view.rows.iter().all(|row| row.dismissed), "完成停留时成功行仍不在列表里");
            assert_eq!(view.status_text(), "更新完成 · 3 / 3");
            assert_eq!(view.badge_progress_text(), "3 / 3");
            assert_eq!(view.progress_k(), 3);
            assert!((view.overall_fraction() - 1.0).abs() < 1e-4, "完成态总进度 = 1.0");
        }
        h.now = 12.2;
        let (action, out) = h.frame(ctrl.view_mut().unwrap(), false, vec![]);
        assert!(action.is_none(), "完成停留首帧不关闭：{action:?}");
        assert_eq!(find_exact(&out.shapes, "更新完成 · 3 / 3").len(), 1, "完成态状态行「更新完成 · 3 / 3」");
        assert!(find_exact(&out.shapes, "关闭").len() == 1, "完成停留右下是「关闭」");
        assert!(row_cards(&out.shapes, inner_w).is_empty(), "完成停留时可见行 0：成功的都移出了");
        assert!(find_exact(&out.shapes, "完成").is_empty(), "窗口里不该残留任何「完成」行标签");
        // 最小化后徽标也按总数显示「3 / 3」，细进度条全满。
        {
            let view = ctrl.view_mut().unwrap();
            view.minimized = true;
            let _ = h.frame(view, false, vec![]);
            let out = h.frame(view, false, vec![]).1;
            assert!(find_card(&out.shapes, WINDOW_W, WINDOW_H).is_none(), "最小化后大窗口不画");
            let badge = badge_rect(h.screen, h.nav_width);
            let card = find_card(&out.shapes, badge.width(), BADGE_H).expect("应画出徽标");
            assert!((card.min - badge.min).length() < 1.0);
            assert_eq!(find_exact(&out.shapes, "模组更新").len(), 1, "徽标第一行是标题「模组更新」");
            let prog = find_exact(&out.shapes, "3 / 3");
            assert_eq!(prog.len(), 1, "徽标第二行是进度「3 / 3」：{prog:?}");
            assert!(badge.contains_rect(prog[0]));
            let tracks = bars_h(&out.shapes, theme::TRACK, BADGE_BAR_H);
            let fills = bars_h(&out.shapes, theme::accent_fill(), BADGE_BAR_H);
            assert_eq!((tracks.len(), fills.len()), (1, 1), "徽标里应有一条细进度条及其填充");
            assert!((fills[0].width() / tracks[0].width() - 1.0).abs() < 0.01, "徽标进度条应全满（总进度含隐藏行 = 1.0）");
            view.minimized = false;
            let _ = h.frame(view, false, vec![]);
            let _ = h.frame(view, false, vec![]);
        }
        h.now = 12.2 + 0.70;
        let (action, out) = h.frame(ctrl.view_mut().unwrap(), false, vec![]);
        assert!(action.is_none(), "停留期内（0.70s）仍在展示");
        assert_eq!(find_exact(&out.shapes, "更新完成 · 3 / 3").len(), 1);
        h.now = 12.2 + COMPLETION_HOLD_SECS as f64 + 0.02;
        let (action, out) = h.frame(ctrl.view_mut().unwrap(), false, vec![]);
        assert_eq!(action, Some(TaskAction::Close), "停留超时仍返回 Close");
        assert!(find_text(&out.shapes, "更新完成").is_empty(), "到期后窗口不再绘制");
        assert!(find_card(&out.shapes, WINDOW_W, WINDOW_H).is_none());
        ctrl.close();
        assert!(!ctrl.is_active());
    }

    #[test]
    fn failed_updates_stay_in_the_download_list_and_survive_finish() {
        let mut h = Harness::new();
        let mut ctrl = TaskController::default();
        let files = vec![
            TaskFile {
                filename: "alpha-new.jar".into(),
                total_bytes: Some(1000),
            },
            TaskFile {
                filename: "beta-new.jar".into(),
                total_bytes: Some(1000),
            },
            TaskFile {
                filename: "gamma-new.jar".into(),
                total_bytes: Some(1000),
            },
        ];
        let (generation, _token) = ctrl.begin_update(files);
        let inner_w = WINDOW_W - 2.0 * WINDOW_PAD;

        // 第 1 个成功 → 移出；第 2 个下载到一半后失败 → 留在列表里标红；第 3 个还没开始。
        ctrl.on_update_file(generation, 0, "alpha-new.jar", Some(1000));
        ctrl.on_update_bytes(generation, 1000, 10.5);
        ctrl.on_update_done(generation, 0, true);
        ctrl.on_update_file(generation, 1, "beta-new.jar", Some(1000));
        ctrl.on_update_bytes(generation, 500, 11.0);
        ctrl.on_update_done(generation, 1, false);
        {
            let view = ctrl.view.as_ref().unwrap();
            assert!(view.rows[0].dismissed, "成功的第 1 行移出");
            assert!(!view.rows[1].dismissed, "失败的第 2 行不能被移出");
            assert!(view.rows[1].failed && view.rows[1].done, "第 2 行标记失败且已结束");
            assert!((view.rows[1].fraction - 0.5).abs() < 1e-4, "失败行保留已下载比例");
            assert_eq!(view.active, 2, "失败后活动行推进到下一个还没结束的第 3 行");
            assert_eq!(view.status_text(), "正在更新模组 · 3 / 3", "失败不改变总序号：第 3 个成为当前行");
        }
        let out = h.warm(ctrl.view_mut().unwrap(), false);
        let cards = row_cards(&out.shapes, inner_w);
        assert_eq!(cards.len(), 2, "列表里应有失败的第 2 行与等待的第 3 行：{cards:?}");
        assert!(find_text(&out.shapes, "alpha-new.jar").is_empty(), "成功的第 1 行已移出");
        assert_eq!(cards[0].fill, theme::DANGER_TINT, "失败行应为 DANGER_TINT 浅红底");
        assert_eq!(
            cards[0].stroke.color,
            theme::hover_fill(theme::DANGER_TINT, theme::DANGER, 0.30),
            "失败行应带淡红描边"
        );
        assert_eq!(cards[1].fill, theme::accent_soft(), "第 3 行成为活动行（浅薄荷底）");
        let failed_name = text_shapes(&out.shapes)
            .into_iter()
            .find(|(t, _, _)| t == "beta-new.jar")
            .expect("失败行文件名应画出");
        assert_eq!(failed_name.2, theme::DANGER, "失败行文件名用 DANGER 红");
        assert!(cards[0].rect.contains_rect(failed_name.1));
        let failed_label = text_shapes(&out.shapes)
            .into_iter()
            .filter(|(t, _, _)| t == "失败")
            .collect::<Vec<_>>();
        assert_eq!(failed_label.len(), 1, "失败行应标「失败」：{failed_label:?}");
        assert_eq!(failed_label[0].2, theme::DANGER);
        assert!(cards[0].rect.contains_rect(failed_label[0].1));
        assert!(
            circle_shapes(&out.shapes).iter().any(|c| c.fill == theme::DANGER
                && (c.radius - 7.5).abs() < 0.01
                && cards[0].rect.contains(c.center)),
            "失败行应有红底白叉圆点"
        );
        assert_eq!(find_exact(&out.shapes, "0%").len(), 1, "第 3 行成为活动行，还没收到字节显示 0%");
        assert!(find_exact(&out.shapes, "等待").is_empty(), "第 3 行已是活动行，不再标「等待」");
        let danger = bars(&out.shapes, theme::DANGER);
        let tracks = bars(&out.shapes, theme::TRACK);
        assert_eq!(danger.len(), 1, "失败行画警示色进度条");
        assert_eq!(tracks.len(), 2, "两条轨道：失败行 + 等待行");
        assert!((danger[0].width() / tracks[0].width() - 0.5).abs() < 0.01, "失败行红条保留 50% 比例");
        assert!(cards[0].rect.contains_rect(danger[0]));
        assert_eq!(find_exact(&out.shapes, "完成").len(), 0, "更新阶段成功行直接移出，不留「完成」标签");

        // 第 3 个成功 → 移出；列表里只剩失败的第 2 行。
        ctrl.on_update_file(generation, 2, "gamma-new.jar", Some(1000));
        ctrl.on_update_bytes(generation, 1000, 12.0);
        ctrl.on_update_done(generation, 2, true);
        {
            let view = ctrl.view.as_ref().unwrap();
            assert!(view.rows[0].dismissed && view.rows[2].dismissed);
            assert!(!view.rows[1].dismissed, "失败行仍在列表里");
            assert_eq!(view.status_text(), "正在更新模组 · 3 / 3");
            assert!(
                (view.overall_fraction() - (1.0 + 0.5 + 1.0) / 3.0).abs() < 1e-4,
                "总进度含移出的成功行与失败行比例，实际 {}",
                view.overall_fraction()
            );
        }
        let out = h.frame(ctrl.view_mut().unwrap(), false, vec![]).1;
        let all = texts(&out.shapes);
        assert!(
            all.iter().all(|(t, _)| t != "alpha-new.jar" && t != "gamma-new.jar"),
            "两个成功行都已移出：{all:?}"
        );
        assert_eq!(find_text(&out.shapes, "beta-new.jar").len(), 1, "失败行仍可见");
        let cards = row_cards(&out.shapes, inner_w);
        assert_eq!(cards.len(), 1, "只剩失败行一张卡片：{cards:?}");
        assert_eq!(cards[0].fill, theme::DANGER_TINT);
        assert_eq!(find_exact(&out.shapes, "失败").len(), 1);
        assert!(find_exact(&out.shapes, "等待").is_empty());

        // 后台收尾进入完成停留：失败行仍在（不被 finish 一并移出），红条保留比例，其它成功行不可见。
        assert!(ctrl.accept_updated(generation));
        {
            let view = ctrl.view.as_ref().unwrap();
            assert!(view.is_finishing());
            assert!(!view.rows[1].dismissed, "finish() 不能把失败行移出列表");
            assert!(view.rows[0].dismissed && view.rows[2].dismissed, "finish() 后所有成功行都在列表外");
            assert_eq!(view.status_text(), "更新完成 · 3 / 3");
            assert_eq!(view.badge_progress_text(), "3 / 3");
        }
        h.now = 12.5;
        let (action, out) = h.frame(ctrl.view_mut().unwrap(), false, vec![]);
        assert!(action.is_none());
        assert_eq!(find_exact(&out.shapes, "更新完成 · 3 / 3").len(), 1);
        let cards = row_cards(&out.shapes, inner_w);
        assert_eq!(cards.len(), 1, "完成停留时列表只剩失败行：{cards:?}");
        assert_eq!(cards[0].fill, theme::DANGER_TINT);
        let failed_name = text_shapes(&out.shapes)
            .into_iter()
            .find(|(t, _, _)| t == "beta-new.jar")
            .expect("失败行文件名仍应画出");
        assert_eq!(failed_name.2, theme::DANGER);
        assert!(cards[0].rect.contains_rect(failed_name.1));
        assert_eq!(find_exact(&out.shapes, "失败").len(), 1);
        let danger = bars(&out.shapes, theme::DANGER);
        let tracks = bars(&out.shapes, theme::TRACK);
        assert_eq!(danger.len(), 1, "完成停留时失败行红条仍在");
        assert_eq!(tracks.len(), 1);
        assert!((danger[0].width() / tracks[0].width() - 0.5).abs() < 0.01, "失败行保留 50% 红条");
        assert!(find_exact(&out.shapes, "关闭").len() == 1);
        assert!(find_exact(&out.shapes, "完成").is_empty(), "成功行已移出，不残留「完成」标签");
        assert!(find_text(&out.shapes, "alpha-new.jar").is_empty() && find_text(&out.shapes, "gamma-new.jar").is_empty());
        h.now = 12.5 + COMPLETION_HOLD_SECS as f64 + 0.02;
        let (action, _) = h.frame(ctrl.view_mut().unwrap(), false, vec![]);
        assert_eq!(action, Some(TaskAction::Close));
    }

    #[test]
    fn checked_files_stay_listed_and_are_never_dismissed() {
        let mut h = Harness::new();
        let mut view = TaskView::check(1, vec!["a.jar".into(), "b.jar".into(), "c.jar".into()]);
        view.apply_check_progress(&check_event(0, 1.0, true));
        view.apply_check_progress(&check_event(1, 1.0, true));
        assert!(view.rows.iter().all(|row| !row.dismissed), "检查阶段完成的行不设置 dismissed");
        let out = h.warm(&mut view, false);
        let inner_w = WINDOW_W - 2.0 * WINDOW_PAD;
        assert_eq!(row_cards(&out.shapes, inner_w).len(), 3, "检查阶段：完成的文件仍留在列表里");
        assert_eq!(find_exact(&out.shapes, "完成").len(), 2, "完成的两行都标「完成」");
        for name in ["a.jar", "b.jar", "c.jar"] {
            assert_eq!(find_text(&out.shapes, name).len(), 1, "{name} 应仍在检查列表里");
        }
        view.finish();
        assert!(view.rows.iter().all(|row| !row.dismissed), "检查阶段 finish() 也不移出任何行");
        let out = h.frame(&mut view, false, vec![]).1;
        assert_eq!(row_cards(&out.shapes, inner_w).len(), 3, "检查完成停留时三行仍全部列出");
        assert_eq!(find_exact(&out.shapes, "完成").len(), 3);
        for name in ["a.jar", "b.jar", "c.jar"] {
            assert_eq!(find_text(&out.shapes, name).len(), 1, "{name} 应仍在检查完成列表里");
        }
        assert_eq!(find_exact(&out.shapes, "检查完成 · 3 / 3").len(), 1);
    }

    #[test]
    fn many_update_rows_scroll_to_the_next_active_row_after_successes_leave() {
        let mut h = Harness::new();
        let mut ctrl = TaskController::default();
        let files: Vec<TaskFile> = (0..12)
            .map(|i| TaskFile {
                filename: format!("mod-{i:02}-new.jar"),
                total_bytes: Some(1000),
            })
            .collect();
        let (generation, _token) = ctrl.begin_update(files);
        let inner_w = WINDOW_W - 2.0 * WINDOW_PAD;
        let window = window_rect(h.screen);
        let list = list_rect(window);
        let _ = h.warm(ctrl.view_mut().unwrap(), false);

        // 12 个待更新模组，逐个成功并移出；每次移出后下一个活动行都应在列表视口里，列表从第一张卡片开始、不留空白。
        for i in 0..10 {
            let name = format!("mod-{i:02}-new.jar");
            ctrl.on_update_file(generation, i, &name, Some(1000));
            ctrl.on_update_bytes(generation, 500, 10.0 + i as f64);
            let out = h.frame(ctrl.view_mut().unwrap(), false, vec![]).1;
            let cards = row_cards(&out.shapes, inner_w);
            assert_eq!(cards.len(), 12 - i, "第 {i} 行下载中：应剩 {} 张卡片", 12 - i);
            assert!(list.contains_rect(cards[0].rect), "第 {i} 行下载中：第一张卡片应在视口内");
            assert_eq!(cards[0].fill, theme::accent_soft(), "第 {i} 行下载中是活动行");
            assert!((cards[0].rect.top() - list.top()).abs() < 1.0, "第 {i} 行下载中：列表从顶部开始");
            ctrl.on_update_done(generation, i, true);
            let mut out = h.frame(ctrl.view_mut().unwrap(), false, vec![]).1;
            for _ in 0..4 {
                let next = find_text(&out.shapes, &format!("mod-{:02}-new.jar", i + 1));
                if next.len() == 1 && list.contains_rect(next[0]) {
                    break;
                }
                out = h.frame(ctrl.view_mut().unwrap(), false, vec![]).1;
            }
            {
                let view = ctrl.view.as_ref().unwrap();
                assert_eq!(view.active, i + 1, "第 {i} 个成功后活动行推进到原始序号 {}", i + 1);
                assert_eq!(
                    view.status_text(),
                    format!("正在更新模组 · {} / 12", i + 2),
                    "第 {i} 个成功后状态行序号仍按原始索引算"
                );
                assert_eq!(view.badge_progress_text(), format!("{} / 12", i + 2));
            }
            let cards = row_cards(&out.shapes, inner_w);
            assert_eq!(cards.len(), 11 - i, "第 {i} 个成功后应剩 {} 张卡片", 11 - i);
            let next_name = format!("mod-{:02}-new.jar", i + 1);
            let next_rect = find_text(&out.shapes, &next_name);
            assert_eq!(next_rect.len(), 1, "下一个活动行 {next_name} 应画出");
            assert!(list.contains_rect(next_rect[0]), "第 {i} 个成功后 {next_name} 应自动滚进视口：{:?} vs {:?}", next_rect[0], list);
            let active_card = cards
                .iter()
                .find(|c| c.rect.contains_rect(next_rect[0]))
                .expect("活动行应落在自己的卡片里");
            assert_eq!(active_card.fill, theme::accent_soft(), "第 {i} 个成功后 {next_name} 是活动行");
            assert!(list.contains_rect(active_card.rect), "活动行卡片应在视口内");
            assert!(find_text(&out.shapes, &name).is_empty(), "已成功移出的 {name} 不该再出现在窗口里");
            assert!(
                (cards[0].rect.top() - list.top()).abs() < 1.0,
                "第 {i} 个成功后列表从第一张卡片开始，不留空白：{:?} vs {:?}",
                cards[0].rect,
                list
            );
        }

        // 第二阶段：失败行留在上面、成功行从中间逐个移出，列表从「滚动到下方」缩回能放下时也不留空白。
        let mut ctrl2 = TaskController::default();
        let files: Vec<TaskFile> = (0..20)
            .map(|i| TaskFile {
                filename: format!("mix-{i:02}-new.jar"),
                total_bytes: Some(1000),
            })
            .collect();
        let (gen2, _token2) = ctrl2.begin_update(files);
        let _ = h.warm(ctrl2.view_mut().unwrap(), false);
        // 前 10 个都失败（留在列表里标红）。
        for i in 0..10 {
            ctrl2.on_update_file(gen2, i, &format!("mix-{i:02}-new.jar"), Some(1000));
            ctrl2.on_update_bytes(gen2, 500, 20.0 + i as f64);
            ctrl2.on_update_done(gen2, i, false);
        }
        // 活动行是第 11 个（mix-10）：上面压着 10 个失败行，列表需要滚动才能看到它。
        let mut out = h.frame(ctrl2.view_mut().unwrap(), false, vec![]).1;
        for _ in 0..6 {
            let active = find_text(&out.shapes, "mix-10-new.jar");
            if active.len() == 1 && list.contains_rect(active[0]) {
                break;
            }
            out = h.frame(ctrl2.view_mut().unwrap(), false, vec![]).1;
        }
        let active = find_text(&out.shapes, "mix-10-new.jar");
        assert_eq!(active.len(), 1);
        assert!(list.contains_rect(active[0]), "mix-10 是活动行，应自动滚进列表视口：{:?} vs {:?}", active[0], list);
        let cards = row_cards(&out.shapes, inner_w);
        assert_eq!(cards.len(), 20, "10 个失败行 + 10 个待更新行都还在列表里");
        assert!(cards[0].rect.top() < list.top() - 1.0, "列表已向下滚动（第一个失败行滚出了视口顶部）");
        assert_eq!(cards[9].fill, theme::DANGER_TINT, "mix-09 失败行留在列表里");
        assert_eq!(cards[10].fill, theme::accent_soft(), "mix-10 是活动行");

        // mix-10..17 逐个成功并移出：活动行推进到 mix-18，仍要自动滚到可见。
        for i in 10..18 {
            ctrl2.on_update_file(gen2, i, &format!("mix-{i:02}-new.jar"), Some(1000));
            ctrl2.on_update_bytes(gen2, 1000, 30.0 + i as f64);
            ctrl2.on_update_done(gen2, i, true);
        }
        let mut out = h.frame(ctrl2.view_mut().unwrap(), false, vec![]).1;
        for _ in 0..6 {
            let active = find_text(&out.shapes, "mix-18-new.jar");
            if active.len() == 1 && list.contains_rect(active[0]) {
                break;
            }
            out = h.frame(ctrl2.view_mut().unwrap(), false, vec![]).1;
        }
        {
            let view = ctrl2.view.as_ref().unwrap();
            assert_eq!(view.active, 18);
            assert_eq!(view.status_text(), "正在更新模组 · 19 / 20");
            assert_eq!(view.rows.iter().filter(|r| r.dismissed).count(), 8);
        }
        let cards = row_cards(&out.shapes, inner_w);
        assert_eq!(cards.len(), 12, "10 个失败行 + mix-18、mix-19：{cards:?}");
        let active = find_text(&out.shapes, "mix-18-new.jar");
        assert_eq!(active.len(), 1);
        assert!(list.contains_rect(active[0]), "成功行移出后活动行 mix-18 应自动滚到可见：{:?} vs {:?}", active[0], list);
        let active_card = cards
            .iter()
            .find(|c| c.rect.contains_rect(active[0]))
            .expect("活动行应落在自己的卡片里");
        assert_eq!(active_card.fill, theme::accent_soft());
        for i in 10..18 {
            let name = format!("mix-{i:02}-new.jar");
            assert!(find_text(&out.shapes, &name).is_empty(), "已成功的 {name} 应移出列表");
        }
        for i in 0..10 {
            assert_eq!(
                find_text(&out.shapes, &format!("mix-{i:02}-new.jar")).len(),
                1,
                "失败行 mix-{i:02} 应仍在列表里"
            );
        }

        // mix-18、mix-19 也成功：活动行（最后一行）已移出，没有可追的行；列表只剩 10 个失败行，
        // 滚动位置应被夹回内容范围、不留空白。
        for i in 18..20 {
            ctrl2.on_update_file(gen2, i, &format!("mix-{i:02}-new.jar"), Some(1000));
            ctrl2.on_update_bytes(gen2, 1000, 40.0 + i as f64);
            ctrl2.on_update_done(gen2, i, true);
        }
        let mut out = h.frame(ctrl2.view_mut().unwrap(), false, vec![]).1;
        for _ in 0..3 {
            out = h.frame(ctrl2.view_mut().unwrap(), false, vec![]).1;
        }
        let cards = row_cards(&out.shapes, inner_w);
        assert_eq!(cards.len(), 10, "只剩 10 个失败行：{cards:?}");
        assert!(cards.iter().all(|c| c.fill == theme::DANGER_TINT), "剩下的全是失败行（没有活动行高亮）");
        assert_eq!(find_text(&out.shapes, "new.jar").len(), 10, "窗口里只剩 10 个失败行文件名");
        let last = cards.last().unwrap();
        assert!(last.rect.bottom() <= list.bottom() + 0.5, "最后一张卡片不应被挤到视口下方：{:?} vs {:?}", last.rect, list);
        assert!(
            last.rect.bottom() >= list.bottom() - 8.0,
            "列表滚到底时最后一张卡片应贴着视口下沿，下面不留空白：{:?} vs {:?}",
            last.rect,
            list
        );
        let visible = cards.iter().filter(|c| list.intersects(c.rect)).count();
        assert!(visible >= 3, "列表下半段应仍有失败行可见：{visible}");
    }
    #[test]
    fn user_wheel_scroll_stops_auto_follow_for_the_rest_of_the_check_task() {
        let names: Vec<String> = (0..34).map(|i| format!("mod-{i:02}-fabric-26.3.jar")).collect();
        let mut view = TaskView::check(1, names.clone());
        assert!(view.follow_active, "新任务默认自动跟随活动行");
        let mut h = Harness::new();
        let window = window_rect(h.screen);
        let list = list_rect(window);
        let _ = h.warm(&mut view, false);

        // 默认：活动行推进到视口外（第 9 行，原始序号 8）时自动滚到它（原有行为不变）。
        for i in 0..8 {
            view.apply_check_progress(&check_event(i, 1.0, true));
        }
        view.apply_check_progress(&check_event(8, 0.4, false));
        let mut out = h.frame(&mut view, false, vec![]).1;
        for _ in 0..5 {
            let active = find_exact(&out.shapes, &names[8]);
            if active.len() == 1 && list.contains_rect(active[0]) {
                break;
            }
            out = h.frame(&mut view, false, vec![]).1;
        }
        assert!(view.follow_active, "没有用户滚动时一直保持自动跟随");
        assert!(list.contains_rect(find_exact(&out.shapes, &names[8])[0]), "默认跟随：活动行第 9 行应自动滚进视口");
        let before = visible_rows(&out.shapes, list, &names);
        assert!(before.contains(&8) && !before.contains(&0), "自动跟随后的可见行：{before:?}");

        // 用户在列表中间向下滚：滚轮事件之后 follow_active 立刻变 false，列表停在用户滚到的位置。
        let wheel_pos = list.center();
        let mut out = h.wheel(&mut view, false, wheel_pos, -4.0, 3);
        assert!(!view.follow_active, "在列表里向下滚轮后应停止自动跟随");
        let after_wheel = visible_rows(&out.shapes, list, &names);
        assert_ne!(after_wheel, before, "滚轮应真的滚动了列表：之前 {before:?}，之后 {after_wheel:?}");
        let first_user = after_wheel[0];
        assert!(first_user > 8, "向下滚后可见行应比活动行（第 9 行）更靠后：{after_wheel:?}");
        assert!(!after_wheel.contains(&8), "活动行第 9 行已滚出视口：{after_wheel:?}");
        let user_top = find_exact(&out.shapes, &names[first_user])[0].top();

        // 之后进度继续推进（连续完成到第 14 行，活动行跑到视口外）：视图不被拉回活动行。
        for i in 8..14 {
            view.apply_check_progress(&check_event(i, 1.0, true));
        }
        view.apply_check_progress(&check_event(14, 0.5, false));
        assert_eq!(view.status_text(), "正在检查更新 · 15 / 34");
        assert_eq!(view.badge_progress_text(), "15 / 34");
        for _ in 0..6 {
            out = h.frame(&mut view, false, vec![]).1;
        }
        assert!(!view.follow_active, "进度事件 / 活动行推进不能恢复自动跟随");
        let still = visible_rows(&out.shapes, list, &names);
        assert_eq!(still, after_wheel, "用户滚动后视图应停在原处，不被拉回活动行：{after_wheel:?} -> {still:?}");
        assert!(
            (find_exact(&out.shapes, &names[first_user])[0].top() - user_top).abs() < 0.5,
            "用户位置（首行 y）不应移动"
        );
        let active_rect = find_exact(&out.shapes, &names[14]);
        assert_eq!(active_rect.len(), 1);
        assert!(!list.contains_rect(active_rect[0]), "活动行第 15 行此时在视口外，但不该被抢回：{:?}", active_rect[0]);
        assert_eq!(find_exact(&out.shapes, "正在检查更新 · 15 / 34").len(), 1, "状态行仍按真实进度更新");

        // 继续向下滚到底：自由向下滚，不被拉回。
        let out = h.wheel(&mut view, false, wheel_pos, -40.0, 4);
        assert!(!view.follow_active);
        let bottom = visible_rows(&out.shapes, list, &names);
        assert!(bottom.contains(&33), "向下滚到底应能看到最后一行：{bottom:?}");
        assert!(bottom[0] > still[0], "继续向下滚，可见行应更靠后：{still:?} -> {bottom:?}");
        let bottom_top = find_exact(&out.shapes, &names[bottom[0]])[0].top();

        // 向上滚也自由：能滚回更靠前的行，但自动跟随不会恢复。
        let out = h.wheel(&mut view, false, wheel_pos, 12.0, 3);
        assert!(!view.follow_active, "向上滚也不恢复自动跟随");
        let up = visible_rows(&out.shapes, list, &names);
        assert!(up[0] < bottom[0], "向上滚后可见行应更靠前：{bottom:?} -> {up:?}");
        assert!(
            find_exact(&out.shapes, &names[bottom[0]])[0].top() > bottom_top - 0.5,
            "向上滚后原先的首行应下移"
        );
        // 再往上滚一些：活动行第 15 行重新进入视口附近，自动跟随仍不恢复。
        let mut out = h.wheel(&mut view, false, wheel_pos, 12.0, 3);
        assert!(!view.follow_active, "滚回活动行也不恢复自动跟随");
        let on_active = visible_rows(&out.shapes, list, &names);
        assert!(on_active[0] < up[0], "继续向上滚，可见行应更靠前：{up:?} -> {on_active:?}");
        // 再把活动行推到视口外（第 26 行），视图仍停在用户滚到的位置，不被拽走。
        for i in 14..25 {
            view.apply_check_progress(&check_event(i, 1.0, true));
        }
        view.apply_check_progress(&check_event(25, 0.3, false));
        for _ in 0..6 {
            out = h.frame(&mut view, false, vec![]).1;
        }
        assert!(!view.follow_active);
        let held = visible_rows(&out.shapes, list, &names);
        assert_eq!(held, on_active, "用户滚回活动行附近后再推进活动行，视图仍不该被拉走：{on_active:?} -> {held:?}");
        assert!(!held.contains(&25), "新活动行第 26 行在视口外：{held:?}");
        assert_eq!(view.status_text(), "正在检查更新 · 26 / 34");

        // 最小化 → 恢复：不重置 follow_active，也不重置用户位置。
        view.minimized = true;
        let _ = h.frame(&mut view, false, vec![]);
        let _ = h.frame(&mut view, false, vec![]);
        assert!(!view.follow_active, "最小化不重置自动跟随开关");
        view.minimized = false;
        let _ = h.frame(&mut view, false, vec![]);
        let mut out = h.frame(&mut view, false, vec![]).1;
        assert!(!view.follow_active, "从徽标恢复大窗口也不恢复自动跟随");
        assert_eq!(visible_rows(&out.shapes, list, &names), held, "恢复大窗口后用户位置仍在");

        // 重绘 / 分栏切换不重置：同一视图继续推进活动行，仍不追。
        view.apply_check_progress(&check_event(25, 1.0, true));
        view.apply_check_progress(&check_event(26, 0.2, false));
        for _ in 0..4 {
            out = h.frame(&mut view, false, vec![]).1;
        }
        assert!(!view.follow_active);
        assert_eq!(visible_rows(&out.shapes, list, &names), held, "活动行再前进也不被拉回");

        // 新任务：begin_check / begin_update 新建的视图重新默认自动跟随。
        let mut ctrl = TaskController::default();
        let (check_gen, _token) = ctrl.begin_check(names.clone());
        {
            let fresh = ctrl.view_mut().unwrap();
            assert_eq!(fresh.generation(), check_gen);
            assert!(fresh.follow_active, "新任务应重新默认自动跟随");
        }
        let (gen2, _token2) = ctrl.begin_update(vec![TaskFile {
            filename: "a.jar".into(),
            total_bytes: Some(10),
        }]);
        assert!(gen2 > check_gen);
        assert!(ctrl.view_mut().unwrap().follow_active, "新的更新任务同样默认自动跟随");
    }

    #[test]
    fn wheel_outside_the_list_and_presses_on_other_controls_keep_following() {
        let names: Vec<String> = (0..34).map(|i| format!("mod-{i:02}-fabric-26.3.jar")).collect();
        let mut view = TaskView::check(1, names.clone());
        let mut h = Harness::new();
        let window = window_rect(h.screen);
        let list = list_rect(window);
        let _ = h.warm(&mut view, false);
        for i in 0..8 {
            view.apply_check_progress(&check_event(i, 1.0, true));
        }
        view.apply_check_progress(&check_event(8, 0.4, false));
        let mut out = h.frame(&mut view, false, vec![]).1;
        for _ in 0..5 {
            let active = find_exact(&out.shapes, &names[8]);
            if active.len() == 1 && list.contains_rect(active[0]) {
                break;
            }
            out = h.frame(&mut view, false, vec![]).1;
        }
        assert!(view.follow_active);
        let followed = visible_rows(&out.shapes, list, &names);
        assert!(followed.contains(&8), "默认跟随：活动行第 9 行在视口里：{followed:?}");

        // 1) 指针在任务窗口的头部（标题 / 状态胶囊）上滚轮：不在列表里，不算用户滚列表。
        let header_pos = egui::pos2(window.center().x, window.top() + 32.0);
        assert!(!list.contains(header_pos) && window.contains(header_pos));
        let out = h.wheel(&mut view, false, header_pos, -6.0, 3);
        assert!(view.follow_active, "指针在窗口头部滚轮不该关闭自动跟随");
        assert_eq!(visible_rows(&out.shapes, list, &names), followed, "头部滚轮不该滚动列表");

        // 2) 指针在底栏上滚轮（「取消」按钮左侧的底栏区域）：不算。
        let footer_pos = egui::pos2(list.left() + 40.0, cancel_button_rect(window).center().y);
        assert!(!list.contains(footer_pos) && window.contains(footer_pos));
        let out = h.wheel(&mut view, false, footer_pos, -6.0, 3);
        assert!(view.follow_active, "指针在底栏滚轮不该关闭自动跟随");
        assert_eq!(visible_rows(&out.shapes, list, &names), followed, "底栏滚轮不该滚动列表");

        // 3) 指针在任务窗口外（底层管理页的位置）滚轮：不算。
        let outside_pos = egui::pos2(40.0, 300.0);
        assert!(!window.contains(outside_pos));
        let out = h.wheel(&mut view, false, outside_pos, -6.0, 3);
        assert!(view.follow_active, "窗口外的滚轮不该关闭自动跟随");
        assert_eq!(visible_rows(&out.shapes, list, &names), followed, "窗口外滚轮不该滚动列表");

        // 4) 横向滚轮（shift+wheel / 触控板横滑）只有横向分量，不算纵向滚动。
        let horizontal_pos = list.center();
        let _ = h.frame(&mut view, false, vec![egui::Event::PointerMoved(horizontal_pos)]);
        let _ = h.frame(&mut view, false, vec![egui::Event::PointerMoved(horizontal_pos)]);
        for _ in 0..3 {
            h.now += 1.0 / 60.0;
            let _ = h.frame(
                &mut view,
                false,
                vec![
                    egui::Event::PointerMoved(horizontal_pos),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Line,
                        delta: egui::vec2(3.0, 0.0),
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Wheel,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
        }
        let out = h.idle(&mut view, false, 30);
        assert!(view.follow_active, "只有横向分量的滚轮不该关闭自动跟随");
        assert_eq!(visible_rows(&out.shapes, list, &names), followed, "横向滚轮不该移动纵向位置");

        // 5) 单纯按住 / 点击列表行卡片（不是滚动条轨道）：不算用户滚动。
        let scroll = h.ctx.style_of(egui::Theme::Light).spacing.scroll;
        let track = scrollbar_track_rect(list, scroll);
        let row_pos = egui::pos2(list.left() + 60.0, list.top() + 20.0);
        assert!(list.contains(row_pos) && !track.contains(row_pos), "行卡片左侧的位置应在轨道之外：{track:?}");
        let _ = h.frame(&mut view, false, vec![egui::Event::PointerMoved(row_pos)]);
        let _ = h.pointer_button(&mut view, false, row_pos, true);
        let _ = h.pointer_button(&mut view, false, row_pos, true);
        assert!(view.follow_active, "按住列表行卡片不该关闭自动跟随");
        let _ = h.pointer_button(&mut view, false, row_pos, false);
        assert!(view.follow_active, "点击列表行卡片不该关闭自动跟随");
        let out = h.idle(&mut view, false, 3);
        assert_eq!(visible_rows(&out.shapes, list, &names), followed, "点行卡片不该滚动列表");

        // 6) 按住底栏「取消」按钮（还没松开，不会触发点击）：不算；松开前把指针移开，避免真的取消任务。
        let cancel_pos = cancel_button_rect(window).center();
        let _ = h.frame(&mut view, false, vec![egui::Event::PointerMoved(cancel_pos)]);
        let _ = h.pointer_button(&mut view, false, cancel_pos, true);
        let _ = h.pointer_button(&mut view, false, cancel_pos, true);
        assert!(view.follow_active, "按住「取消」按钮不该关闭自动跟随");
        let away = egui::pos2(window.center().x, window.top() + 30.0);
        let _ = h.frame(&mut view, false, vec![egui::Event::PointerMoved(away)]);
        let _ = h.pointer_button(&mut view, false, away, false);
        assert!(view.follow_active, "在「取消」上按下再移开松开，不该关闭自动跟随");
        assert!(view.is_running() && !view.is_finishing(), "任务仍在进行，没有被误取消");

        // 跟随仍然有效：活动行推进到视口外（第 21 行）后，视图自动滚到它。
        for i in 8..20 {
            view.apply_check_progress(&check_event(i, 1.0, true));
        }
        view.apply_check_progress(&check_event(20, 0.5, false));
        let mut out = h.frame(&mut view, false, vec![]).1;
        for _ in 0..6 {
            let active = find_exact(&out.shapes, &names[20]);
            if active.len() == 1 && list.contains_rect(active[0]) {
                break;
            }
            out = h.frame(&mut view, false, vec![]).1;
        }
        assert!(view.follow_active, "上述操作之后仍保持自动跟随");
        assert!(
            list.contains_rect(find_exact(&out.shapes, &names[20])[0]),
            "自动跟随仍会把新的活动行（第 21 行）滚进视口：{:?}",
            visible_rows(&out.shapes, list, &names)
        );
    }

    #[test]
    fn scrollbar_track_geometry_and_press_detection() {
        let content = screen(900.0, 620.0);
        let window = window_rect(content);
        let list = list_rect(window);
        let default_scroll = egui::style::ScrollStyle::default();
        // 默认样式（bar_outer_margin = 0）：轨道是内容右沿往左一条，宽 = bar_width，纵向覆盖整个列表视口。
        let track = scrollbar_track_rect(list, default_scroll);
        assert!((track.width() - default_scroll.bar_width).abs() < 0.01, "轨道宽应为 bar_width：{track:?}");
        assert!((track.right() - list.right()).abs() < 0.01, "默认轨道右沿贴内容右沿：{track:?}");
        assert!((track.left() - (list.right() - default_scroll.bar_width)).abs() < 0.01, "轨道左沿 = 内容右沿 - bar_width：{track:?}");
        assert!((track.top() - list.top()).abs() < 0.01 && (track.bottom() - list.bottom()).abs() < 0.01, "轨道纵向覆盖整个列表视口：{track:?}");
        // 轨道内按下算。
        assert!(is_scrollbar_press(Some(track.center()), track), "轨道正中按下算");
        assert!(is_scrollbar_press(Some(track.left_top() + egui::vec2(0.5, 0.5)), track), "轨道左上角按下算");
        assert!(is_scrollbar_press(Some(track.right_bottom() - egui::vec2(0.5, 0.5)), track), "轨道右下角按下算");
        // 轨道外、行卡片、标题、取消按钮、没按着都不算。
        assert!(!is_scrollbar_press(None, track), "没按着不算");
        assert!(!is_scrollbar_press(Some(egui::pos2(track.left() - 1.0, list.center().y)), track), "轨道左侧紧邻的行卡片不算");
        assert!(!is_scrollbar_press(Some(list.center()), track), "行卡片中间不算");
        assert!(!is_scrollbar_press(Some(egui::pos2(list.left() + 40.0, list.top() + 20.0)), track), "第一张行卡片不算");
        assert!(!is_scrollbar_press(Some(egui::pos2(window.center().x, window.top() + 30.0)), track), "窗口头部（标题）不算");
        assert!(!is_scrollbar_press(Some(header_icon_rect(window).center()), track), "头部图标块不算");
        assert!(!is_scrollbar_press(Some(cancel_button_rect(window).center()), track), "底栏「取消」按钮不算");
        assert!(!is_scrollbar_press(Some(egui::pos2(track.center().x, list.bottom() + 4.0)), track), "轨道下方（分隔线 / 底栏）不算");
        assert!(!is_scrollbar_press(Some(egui::pos2(track.center().x, list.top() - 4.0)), track), "轨道上方（头部）不算");
        assert!(!is_scrollbar_press(Some(egui::pos2(window.left() + 20.0, list.center().y)), track), "窗口左侧内边距不算");
        assert!(!is_scrollbar_press(Some(egui::pos2(content.left() + 40.0, list.center().y)), track), "任务窗口外（底层管理页）不算");
        // 主题把 bar_outer_margin 外推成负值（-12）：轨道整体落在内容右沿外侧的留白里。
        let outside = egui::style::ScrollStyle {
            bar_outer_margin: -12.0,
            ..default_scroll
        };
        let track_out = scrollbar_track_rect(list, outside);
        assert!((track_out.left() - (list.right() + 2.0)).abs() < 0.01, "外推轨道左沿 = 内容右沿 + 2：{track_out:?}");
        assert!((track_out.right() - (list.right() + 12.0)).abs() < 0.01, "外推轨道右沿 = 内容右沿 + 12：{track_out:?}");
        assert!(track_out.left() > list.right(), "外推后轨道完全在内容右沿之外，不压行卡片");
        assert!(window.contains_rect(track_out), "外推轨道仍落在任务窗口内（右侧内边距留白里）：{track_out:?}");
        assert!(is_scrollbar_press(Some(track_out.center()), track_out));
        assert!(!is_scrollbar_press(Some(egui::pos2(list.right() - 1.0, list.center().y)), track_out), "外推时行卡片最右 1px 也不算滚动条");
        assert!(!is_scrollbar_press(Some(egui::pos2(track_out.right() + 1.0, list.center().y)), track_out), "外推轨道右侧的窗口留白不算");
        // 外推后的轨道与行卡片不重叠：轨道左沿在内容右沿之外。
        let row_card = egui::Rect::from_min_size(list.min, egui::vec2(list.width(), ROW_H));
        assert!(!track_out.intersects(row_card), "外推轨道不与行卡片相交");
    }

    #[test]
    fn dragging_the_scrollbar_takes_over_scrolling_from_auto_follow() {
        let names: Vec<String> = (0..34).map(|i| format!("mod-{i:02}-fabric-26.3.jar")).collect();
        let mut view = TaskView::check(1, names.clone());
        let mut h = Harness::new();
        let window = window_rect(h.screen);
        let list = list_rect(window);
        let _ = h.warm(&mut view, false);
        for i in 0..2 {
            view.apply_check_progress(&check_event(i, 1.0, true));
        }
        view.apply_check_progress(&check_event(2, 0.5, false));
        let mut out = h.frame(&mut view, false, vec![]).1;
        for _ in 0..5 {
            let active = find_exact(&out.shapes, &names[2]);
            if active.len() == 1 && list.contains_rect(active[0]) {
                break;
            }
            out = h.frame(&mut view, false, vec![]).1;
        }
        assert!(view.follow_active);
        let followed = visible_rows(&out.shapes, list, &names);
        assert!(followed.contains(&2), "默认跟随：活动行第 3 行在视口里：{followed:?}");

        // 让滚动条淡入到位（34 行 > 一屏 4 行，右侧纵向滚动条会出现并登记为可交互控件）。
        let _ = h.idle(&mut view, false, 30);
        let track = scrollbar_track_rect(list, h.ctx.style_of(egui::Theme::Light).spacing.scroll);
        assert!(!track.is_negative() && track.height() > 0.0, "滚动条轨道应在列表右侧：{track:?}");

        // 在轨道上按下主键（轨道中段，不在滑块上 → 点击轨道跳转）：这一帧 follow_active 立即变 false。
        let press_pos = egui::pos2(track.center().x, list.top() + 60.0);
        assert!(track.contains(press_pos));
        let _ = h.frame(&mut view, false, vec![egui::Event::PointerMoved(press_pos)]);
        let _ = h.frame(&mut view, false, vec![egui::Event::PointerMoved(press_pos)]);
        let _ = h.pointer_button(&mut view, false, press_pos, true);
        assert!(!view.follow_active, "在滚动条轨道上按下主键应立刻停止自动跟随");
        // egui 的 ScrollArea 在 end() 里才按指针位置更新偏移，行是在那之前画的：下一帧才看得到滚动结果。
        let out = h.move_pointer(&mut view, false, press_pos);
        let after_press = visible_rows(&out.shapes, list, &names);
        assert_ne!(after_press, followed, "点击滚动条轨道应让列表滚到对应位置：{followed:?} -> {after_press:?}");
        assert!(!after_press.contains(&2), "列表已离开活动行附近：{after_press:?}");

        // 按住沿轨道向下拖（100 → 235，最后拖到底）：滑块跟着走，列表继续向下滚；每一帧都不恢复自动跟随。
        let mut last = after_press.clone();
        for dy in [100.0_f32, 140.0, 180.0, 225.0, 235.0] {
            let p = egui::pos2(track.center().x, list.top() + dy);
            let out = h.move_pointer(&mut view, false, p);
            assert!(!view.follow_active, "拖动滚动条到 y=+{dy} 期间一直由用户接管");
            last = visible_rows(&out.shapes, list, &names);
        }
        assert!(last[0] > after_press[0], "向下拖动滚动条后列表应继续向下滚：{after_press:?} -> {last:?}");
        assert!(last.contains(&33), "拖到列表下部应能看到最后一行：{last:?}");

        // 松开：不恢复自动跟随，列表停在用户拖到的位置。
        let release_pos = egui::pos2(track.center().x, list.top() + 235.0);
        let mut out = h.pointer_button(&mut view, false, release_pos, false);
        assert!(!view.follow_active, "松开滚动条后不恢复自动跟随");
        let user_view = visible_rows(&out.shapes, list, &names);
        assert_eq!(user_view, last, "松开那一帧列表位置不变：{last:?} -> {user_view:?}");
        let user_top = find_exact(&out.shapes, &names[user_view[0]])[0].top();

        // 之后活动行一路推进到第 19 行：视图停在用户拖到的位置，不被拉回活动行。
        for i in 2..18 {
            view.apply_check_progress(&check_event(i, 1.0, true));
        }
        view.apply_check_progress(&check_event(18, 0.4, false));
        for _ in 0..8 {
            out = h.frame(&mut view, false, vec![]).1;
        }
        assert!(!view.follow_active);
        assert_eq!(
            visible_rows(&out.shapes, list, &names),
            user_view,
            "拖过滚动条后活动行推进不再抢回滚动位置：{user_view:?}"
        );
        assert!((find_exact(&out.shapes, &names[user_view[0]])[0].top() - user_top).abs() < 0.5, "用户位置（首行 y）不变");
        assert!(!user_view.contains(&18), "活动行第 19 行在视口外：{user_view:?}");
        assert_eq!(view.status_text(), "正在检查更新 · 19 / 34");
        assert_eq!(view.badge_progress_text(), "19 / 34");

        // 拖过滚动条之后，滚轮依然自由：向上滚能回去，且不会恢复自动跟随。
        let out = h.wheel(&mut view, false, list.center(), 14.0, 3);
        assert!(!view.follow_active, "拖过滚动条后再滚轮也不恢复自动跟随");
        let up = visible_rows(&out.shapes, list, &names);
        assert!(up[0] < user_view[0], "向上滚后可见行应更靠前：{user_view:?} -> {up:?}");
    }

    #[test]
    fn update_scroll_position_is_kept_when_successful_rows_leave_after_user_scrolls() {
        let names: Vec<String> = (0..16).map(|i| format!("mod-{i:02}-new.jar")).collect();
        let mut view = TaskView::update(
            1,
            names
                .iter()
                .map(|name| TaskFile {
                    filename: name.clone(),
                    total_bytes: Some(1000),
                })
                .collect(),
        );
        assert!(view.follow_active, "新的更新任务默认自动跟随");
        let mut h = Harness::new();
        let window = window_rect(h.screen);
        let list = list_rect(window);
        let inner_w = WINDOW_W - 2.0 * WINDOW_PAD;
        let _ = h.warm(&mut view, false);
        // 前 6 个模组逐个下载并成功（立即移出列表）：活动行推进到第 7 个（原始序号 6）。
        for (i, name) in names.iter().enumerate().take(6) {
            view.apply_update_file(i, name, Some(1000));
            view.apply_update_bytes(500, 10.0 + i as f64);
            view.apply_update_bytes(1000, 10.5 + i as f64);
            view.apply_update_done(i, true);
        }
        assert_eq!(view.active, 6);
        assert_eq!(view.status_text(), "正在更新模组 · 7 / 16");
        let mut out = h.frame(&mut view, false, vec![]).1;
        for _ in 0..5 {
            let active = find_exact(&out.shapes, &names[6]);
            if active.len() == 1 && list.contains_rect(active[0]) {
                break;
            }
            out = h.frame(&mut view, false, vec![]).1;
        }
        assert!(view.follow_active);
        let followed = visible_rows(&out.shapes, list, &names);
        assert!(followed.contains(&6), "默认跟随：活动行（第 7 个模组）在视口里：{followed:?}");
        assert!(followed.iter().all(|i| *i >= 6), "前 6 个成功行已移出，不在窗口里：{followed:?}");

        // 用户滚轮向下滚到列表下部：接管滚动。
        let mut out = h.wheel(&mut view, false, list.center(), -20.0, 3);
        assert!(!view.follow_active, "更新阶段在列表里滚轮同样停止自动跟随");
        let user_view = visible_rows(&out.shapes, list, &names);
        assert!(user_view[0] > 6, "向下滚后可见的是更靠后的待更新模组：{user_view:?}");
        assert!(user_view.contains(&15), "滚到底能看到最后一个模组：{user_view:?}");
        let user_top = find_exact(&out.shapes, &names[user_view[0]])[0].top();

        // 接着第 7~10 个模组下载成功并移出列表（列表内容变短、仍在滚动范围里）：不把视图拉回活动行。
        for (i, name) in names.iter().enumerate().take(10).skip(6) {
            view.apply_update_file(i, name, Some(1000));
            view.apply_update_bytes(500, 20.0 + i as f64);
            view.apply_update_done(i, true);
        }
        assert_eq!(view.active, 10);
        assert_eq!(view.status_text(), "正在更新模组 · 11 / 16");
        for _ in 0..6 {
            out = h.frame(&mut view, false, vec![]).1;
        }
        assert!(!view.follow_active, "成功行移出列表不恢复自动跟随");
        let after_leave = visible_rows(&out.shapes, list, &names);
        assert!(
            !after_leave.contains(&10),
            "活动行（第 11 个模组）此时在视口外，不该被抢回（跟随仍开着的话会被滚到顶部显示它）：{after_leave:?}"
        );
        assert!(after_leave.contains(&15), "仍应能看到列表末尾：{after_leave:?}");
        assert!(after_leave[0] >= 11, "列表停在用户所在的下部，而不是被拉回顶部或活动行：{after_leave:?}");
        assert!(
            find_exact(&out.shapes, &names[user_view[0]])[0].top() <= user_top + 0.5,
            "用户原先的位置只向上夹取，不会往下跳"
        );
        // 没有空白：egui 只是把偏移夹回新的内容范围（6 行 352 高、视口 240 → 偏移 112），最后一张卡片贴着视口下沿。
        let cards = row_cards(&out.shapes, inner_w);
        assert_eq!(cards.len(), 6, "剩余 6 个待更新模组各一张卡片：{cards:?}");
        let last_card = cards.last().unwrap();
        assert!(
            (last_card.rect.bottom() - list.bottom()).abs() < 1.0,
            "内容被夹到底部时最后一张卡片贴着视口下沿，不留空白：{:?} vs {:?}",
            last_card.rect,
            list
        );
        assert!(cards[0].rect.top() < list.top(), "列表已向上夹取（第一张卡片一部分滚出视口顶部）");

        // 第 11、12 个也成功：列表只剩 4 个（内容 232 高 ≤ 视口 240），偏移夹回 0，全部可见；仍不恢复自动跟随。
        for (i, name) in names.iter().enumerate().take(12).skip(10) {
            view.apply_update_file(i, name, Some(1000));
            view.apply_update_done(i, true);
        }
        for _ in 0..6 {
            out = h.frame(&mut view, false, vec![]).1;
        }
        assert!(!view.follow_active, "列表缩短到放得下也不恢复自动跟随");
        let fits = visible_rows(&out.shapes, list, &names);
        assert_eq!(fits, vec![12, 13, 14, 15], "列表只剩 4 个时全部可见、不留空白：{fits:?}");
        let cards = row_cards(&out.shapes, inner_w);
        assert_eq!(cards.len(), 4);
        assert!((cards[0].rect.top() - list.top()).abs() < 1.0, "列表回到顶部：{:?} vs {:?}", cards[0].rect, list);

        // 失败行留在列表里、成功行继续移出；完成停留与自动关闭照旧。
        view.apply_update_file(12, &names[12], Some(1000));
        view.apply_update_bytes(400, 30.0);
        view.apply_update_done(12, false);
        {
            let rows = &view.rows;
            assert!(!rows[12].dismissed && rows[12].failed, "失败行留在列表里");
        }
        for (i, name) in names.iter().enumerate().take(16).skip(13) {
            view.apply_update_file(i, name, Some(1000));
            view.apply_update_done(i, true);
        }
        view.finish();
        assert_eq!(view.status_text(), "更新完成 · 16 / 16");
        assert!(!view.follow_active);
        h.now = 40.0;
        let (action, out) = h.frame(&mut view, false, vec![]);
        assert!(action.is_none(), "完成停留首帧不关闭");
        let visible_failed = visible_rows(&out.shapes, list, &names);
        assert_eq!(visible_failed, vec![12], "完成停留时列表只剩失败的第 13 个模组：{visible_failed:?}");
        assert!(!view.follow_active);
        h.now = 40.0 + COMPLETION_HOLD_SECS as f64 + 0.02;
        let (action, out) = h.frame(&mut view, false, vec![]);
        assert_eq!(action, Some(TaskAction::Close), "停留到期仍自动关闭");
        assert!(find_card(&out.shapes, WINDOW_W, WINDOW_H).is_none());
    }

    #[test]
    fn minimizing_morphs_one_card_into_the_badge_then_settles_as_the_static_badge() {
        let mut h = Harness::new();
        let content = h.screen;
        let window = window_rect(content);
        let badge = badge_rect(content, h.nav_width);
        assert!((badge.width() - 154.0).abs() < 0.01, "管理页左栏 178 → 徽标 154 宽：{badge:?}");
        let mut task = TaskView::check(
            1,
            vec!["a.jar".into(), "b.jar".into(), "c.jar".into(), "d.jar".into()],
        );
        task.apply_check_progress(&check_event(0, 1.0, true));
        task.apply_check_progress(&check_event(1, 0.5, false));
        let view = &mut task;
        let _ = h.warm(view, true);
        h.now = 10.2; // 出现淡入（0.14s）已结束
        let out = h.frame(view, true, vec![]).1;

        // —— 静止大窗口：就是一张 520×390 的实底卡片，圆角 16、深投影（模糊 32）——
        let rest = morph_card(&out.shapes).expect("静止大窗口应是一张白底卡片");
        assert!((rest.rect.min - window.min).length() < 0.01, "静止大窗口卡片应在 window_rect {window:?}：{:?}", rest.rect);
        assert!((rest.rect.size() - window.size()).length() < 0.01);
        assert_eq!(rest.corner_radius, egui::CornerRadius::same(WINDOW_RADIUS));
        assert_eq!(rest.fill, WINDOW_FILL);
        assert_eq!(rest.fill.a(), 255);
        assert_eq!(shadow_blurs(&out.shapes), vec![32.0], "静止大窗口只有一层模糊 32 的投影");
        assert!(!view.is_morphing() && !view.minimized);
        assert_eq!(find_exact(&out.shapes, "正在检查更新 · 2 / 4").len(), 1);
        assert!(find_exact(&out.shapes, "2 / 4").is_empty(), "大窗口里没有徽标那行进度数字");

        // —— 点右上向下折角箭头：进入缩小过渡（不是瞬切）——
        let t0 = h.now;
        let min_btn = minimize_button_rect(window);
        let _ = h.frame(view, true, vec![]);
        let _ = h.frame(view, true, vec![]);
        let _ = h.frame(view, true, vec![egui::Event::PointerMoved(min_btn.center())]);
        let _ = h.frame(view, true, vec![press(min_btn.center(), true)]);
        let (action, out) = h.frame(view, true, vec![press(min_btn.center(), false)]);
        assert!(action.is_none());
        assert!(view.is_morphing(), "点箭头后应进入缩小过渡（不是瞬切）");
        assert!(!view.minimized, "过渡没走完之前还没有落到徽标形态");
        let morph = view.morph.expect("应有过渡状态");
        assert_eq!(morph.dir, MorphDir::Minimizing);
        assert_eq!(morph.started, t0, "过渡从点击那一刻开始计时");
        assert_eq!(morph.from, window, "缩小从大窗口矩形出发");
        // 点击那一帧仍画着完整的大窗口（起点，不跳帧）
        let click_card = morph_card(&out.shapes).expect("点击帧仍画大窗口");
        assert!((click_card.rect.min - window.min).length() < 0.01, "点击帧卡片还在大窗口原位：{:?}", click_card.rect);
        assert_eq!(click_card.corner_radius, egui::CornerRadius::same(WINDOW_RADIUS));
        assert_eq!(text_alpha(&out.shapes, "正在检查更新 · 2 / 4"), Some(255));

        let d = MORPH_SECS as f64;

        // —— 0.25D：卡片离开窗口、向徽标靠近；大窗口内容变淡；徽标内容还没出现 ——
        h.now = t0 + d * 0.25;
        let out = h.frame(view, true, vec![]).1;
        let c25 = morph_card(&out.shapes).expect("0.25D 应画飞行卡片");
        let card_25 = c25.rect;
        assert!(card_25.width() < window.width() && card_25.width() > badge.width(), "宽应严格介于大窗口与徽标之间：{:?}", card_25);
        assert!(card_25.height() < window.height() && card_25.height() > badge.height(), "高应严格介于大窗口与徽标之间：{:?}", card_25);
        assert!(card_25.left() < window.left() && card_25.left() > badge.left(), "左边向徽标方向（左）移动：{:?}", card_25);
        assert!(card_25.bottom() > window.bottom() && card_25.bottom() < badge.bottom(), "底边向下移动：{:?}", card_25);
        assert!(card_25.right() < window.right() && card_25.right() > badge.right(), "右边向左收：{:?}", card_25);
        assert!(card_25.top() > window.top() && card_25.top() < badge.top(), "顶边向下收：{:?}", card_25);
        assert_eq!(c25.fill, WINDOW_FILL);
        assert_eq!(c25.fill.a(), 255, "飞行卡片必须实底不透明，不能透出底下的模组列表");
        assert_eq!(c25.stroke.color, theme::BORDER);
        assert_eq!(c25.stroke.width, 1.0);
        assert!(
            c25.corner_radius.nw >= BADGE_RADIUS && c25.corner_radius.nw <= WINDOW_RADIUS,
            "圆角在 16 → 14 之间：{:?}",
            c25.corner_radius
        );
        let blurs_25 = shadow_blurs(&out.shapes);
        assert_eq!(blurs_25.len(), 1, "过渡中只有飞行卡片这一层投影：{blurs_25:?}");
        assert!(blurs_25[0] < 32.0 && blurs_25[0] > 16.0, "投影随卡片收拢（32 → 16）：{blurs_25:?}");
        let alpha_25 = text_alpha(&out.shapes, "正在检查更新 · 2 / 4").expect("0.25D 大窗口状态行还在淡出中");
        assert!(alpha_25 > 0 && alpha_25 < 255, "大窗口内容应已变淡：alpha={alpha_25}");
        assert!(
            text_alpha(&out.shapes, "取消").is_some_and(|a| a > 0 && a < 255),
            "底栏「取消」也随大窗口内容一起淡出"
        );
        assert!(find_exact(&out.shapes, "2 / 4").is_empty(), "0.25D 徽标进度还没到淡入时机");
        assert_content_clipped_to(&out.shapes, card_25, content);

        // 缩小途中点旧热区（最小化键 / 取消键 / 还没出现的徽标位置）：一律不生效，也不重启动画。
        assert_eq!(h.click(view, true, min_btn.center()), None, "缩小途中点旧最小化热区不该触发动作");
        assert_eq!(
            h.click(view, true, cancel_button_rect(window).center()),
            None,
            "缩小途中点旧「取消」热区不该取消任务"
        );
        assert_eq!(h.click(view, true, badge.center()), None, "徽标还没出现，点那个位置不该触发恢复");
        let morph = view.morph.expect("误触后过渡仍在");
        assert_eq!((morph.dir, morph.started), (MorphDir::Minimizing, t0), "误触不能重启动画或改变方向");
        assert!(view.is_running() && !view.minimized && !view.is_finishing(), "任务照常在跑，没有被误取消");

        // —— 0.5D：大窗口内容已完全淡出、徽标内容还没浮现（一张纯白卡片在飞）；进度照常推进 ——
        view.apply_check_progress(&check_event(1, 1.0, true));
        view.apply_check_progress(&check_event(2, 0.5, false));
        h.now = t0 + d * 0.5;
        let out = h.frame(view, true, vec![]).1;
        let c50 = morph_card(&out.shapes).expect("0.5D 应画飞行卡片");
        let card_50 = c50.rect;
        assert!(card_50.width() < card_25.width() && card_50.width() > badge.width(), "宽度应单调递减：{:?} -> {:?}", card_25, card_50);
        assert!(card_50.height() < card_25.height() && card_50.height() > badge.height(), "高度应单调递减");
        assert!(card_50.left() < card_25.left() && card_50.left() > badge.left(), "左边持续向左：{:?} -> {:?}", card_25, card_50);
        assert!(card_50.bottom() > card_25.bottom() && card_50.bottom() < badge.bottom(), "底边持续向下");
        assert!(card_50.right() < card_25.right() && card_50.right() > badge.right(), "右边持续向左收");
        assert!(card_50.top() > card_25.top() && card_50.top() < badge.top(), "顶边持续向下收");
        assert!(texts(&out.shapes).is_empty(), "0.5D 卡片上不该有任何文字（旧内容已淡尽、新内容未出现）：{:?}", texts(&out.shapes));
        assert_eq!(shadow_blurs(&out.shapes), vec![24.0], "缓动到一半（eased = 0.5）：投影模糊 32 → 24");
        assert_eq!(c50.corner_radius, egui::CornerRadius::same(15), "缓动到一半：圆角 16 → 15");
        assert_eq!(view.status_text(), "正在检查更新 · 3 / 4");
        assert_eq!(view.badge_progress_text(), "3 / 4");
        let drawn = out
            .shapes
            .iter()
            .filter(|cs| !matches!(cs.shape, egui::epaint::Shape::Noop))
            .count();
        assert_eq!(drawn, 2, "0.5D 卡片上只剩卡片本身与它的投影两张形状（没有旧帧残留、没有文字）");

        // —— 0.75D：徽标内容淡入（标题 + 实时进度「3 / 4」），跟着卡片一起收拢，不越出卡片 ——
        h.now = t0 + d * 0.75;
        let out = h.frame(view, true, vec![]).1;
        let c75 = morph_card(&out.shapes).expect("0.75D 应画飞行卡片");
        let card_75 = c75.rect;
        assert!(card_75.width() < card_50.width() && card_75.width() > badge.width(), "宽度应继续递减：{:?} -> {:?}", card_50, card_75);
        assert!(card_75.height() < card_50.height() && card_75.height() > badge.height());
        assert!(card_75.left() < card_50.left() && card_75.left() > badge.left());
        assert!(card_75.bottom() > card_50.bottom() && card_75.bottom() < badge.bottom());
        let title_75 = find_exact(&out.shapes, "模组更新检查");
        assert_eq!(title_75.len(), 1, "0.75D 徽标标题应已淡入：{:?}", texts(&out.shapes));
        assert!(card_75.contains_rect(title_75[0]), "徽标标题 {:?} 不能越出飞行卡片 {card_75:?}", title_75[0]);
        let alpha_title = text_alpha(&out.shapes, "模组更新检查").unwrap();
        assert!(alpha_title > 0 && alpha_title < 255, "0.75D 徽标标题还在淡入：alpha={alpha_title}");
        let progress_75 = find_exact(&out.shapes, "3 / 4");
        assert_eq!(progress_75.len(), 1, "过渡途中推进的进度应实时反映在徽标上：{:?}", texts(&out.shapes));
        assert!(card_75.contains_rect(progress_75[0]), "徽标进度 {:?} 不能越出飞行卡片 {card_75:?}", progress_75[0]);
        let alpha_progress = text_alpha(&out.shapes, "3 / 4").unwrap();
        assert!(alpha_progress > 0 && alpha_progress < 255, "0.75D 徽标进度还在淡入：alpha={alpha_progress}");
        assert!(find_text(&out.shapes, "正在检查更新").is_empty(), "0.75D 不该还有大窗口状态行");
        assert_eq!(shadow_blurs(&out.shapes), vec![17.0], "0.75D 投影已接近徽标的 16（eased = 0.9375）");
        assert_eq!(c75.corner_radius, egui::CornerRadius::same(14), "0.75D 圆角已收到 14（eased = 0.9375）");
        assert_content_clipped_to(&out.shapes, card_75, content);
        assert_eq!(
            h.click(view, true, cancel_button_rect(window).center()),
            None,
            "0.75D 点旧「取消」热区仍不该取消任务"
        );
        assert_eq!(h.click(view, true, badge.center()), None, "0.75D 点还没落定的徽标位置不该触发恢复");
        assert!(view.is_running() && view.is_morphing() && view.morph.unwrap().started == t0, "误触不改变过渡状态");

        // —— D：过渡结束，落到静态徽标（同一帧就画出静态徽标，不闪空白帧）——
        h.now = t0 + d + 0.001;
        let (action, out) = h.frame(view, true, vec![]);
        assert!(action.is_none());
        assert!(!view.is_morphing(), "到 D 后过渡应结束");
        assert!(view.minimized, "到 D 后 minimized 才置 true（停在徽标形态）");
        let settled = morph_card(&out.shapes).expect("到 D 的同一帧就应画出静态徽标");
        assert!(
            (settled.rect.min - badge.min).length() < 0.01 && (settled.rect.size() - badge.size()).length() < 0.01,
            "静态徽标应精确落在 badge_rect {badge:?}：{:?}",
            settled.rect
        );
        assert_eq!(settled.corner_radius, egui::CornerRadius::same(BADGE_RADIUS));
        assert_eq!(settled.fill, WINDOW_FILL);
        assert_eq!(settled.fill.a(), 255);
        assert_eq!(settled.stroke.color, theme::BORDER);
        assert_eq!(shadow_blurs(&out.shapes), vec![16.0], "静态徽标是徽标自己的轻投影（模糊 16）");
        assert_eq!(text_alpha(&out.shapes, "模组更新检查"), Some(255), "静态徽标标题完全不透明");
        assert_eq!(text_alpha(&out.shapes, "3 / 4"), Some(255), "静态徽标进度完全不透明");
        assert!(find_text(&out.shapes, "正在检查更新").is_empty(), "落到徽标后不该还有大窗口状态行");
        assert!(find_exact(&out.shapes, "取消").is_empty(), "落到徽标后不该还有大窗口底栏");
        let lines = texts(&out.shapes);
        assert_eq!(lines.len(), 2, "静态徽标只有两行字（标题 + 进度）：{lines:?}");
        for (_, rect) in &lines {
            assert!(badge.contains_rect(*rect), "徽标文字 {rect:?} 越出徽标 {badge:?}");
        }
        // 到 D 后：进度继续更新只改徽标文字；点徽标可以再次开始（放大）过渡。
        view.apply_check_progress(&check_event(2, 1.0, true));
        view.apply_check_progress(&check_event(3, 0.5, false));
        let out = h.frame(view, true, vec![]).1;
        assert_eq!(find_exact(&out.shapes, "4 / 4").len(), 1, "落定后的徽标继续跟随真实进度");
    }

    #[test]
    fn restoring_morphs_the_badge_back_into_the_window_and_restores_interaction() {
        let mut h = Harness::new();
        let content = h.screen;
        let window = window_rect(content);
        let badge = badge_rect(content, h.nav_width);
        let mut task = TaskView::check(
            1,
            vec!["a.jar".into(), "b.jar".into(), "c.jar".into(), "d.jar".into()],
        );
        task.apply_check_progress(&check_event(0, 1.0, true));
        task.apply_check_progress(&check_event(1, 0.5, false));
        let view = &mut task;
        let _ = h.warm(view, true);
        h.now = 10.2;
        let _ = h.frame(view, true, vec![]); // 先画一帧大窗口（窗口 Area 已登记，等同真实流程里先有大窗口）
        view.minimized = true;
        let _ = h.frame(view, true, vec![]); // 徽标 Area 第一次出现：sizing pass
        let out = h.frame(view, true, vec![]).1;

        // —— 静止徽标：122/154×56 的实底卡片，圆角 14、轻投影（模糊 16）——
        let static_badge = morph_card(&out.shapes).expect("静止徽标应是一张白底卡片");
        assert!(
            (static_badge.rect.min - badge.min).length() < 0.01 && (static_badge.rect.size() - badge.size()).length() < 0.01,
            "起点：静态徽标 {badge:?}，实际 {:?}",
            static_badge.rect
        );
        assert_eq!(static_badge.corner_radius, egui::CornerRadius::same(BADGE_RADIUS));
        assert_eq!(shadow_blurs(&out.shapes), vec![16.0]);
        assert_eq!(find_exact(&out.shapes, "2 / 4").len(), 1);
        assert!(find_text(&out.shapes, "正在检查更新").is_empty());

        // —— 点徽标：进入放大过渡（不是瞬切）——
        let t0 = h.now;
        let _ = h.frame(view, true, vec![]);
        let _ = h.frame(view, true, vec![]);
        let _ = h.frame(view, true, vec![egui::Event::PointerMoved(badge.center())]);
        let _ = h.frame(view, true, vec![press(badge.center(), true)]);
        let (action, out) = h.frame(view, true, vec![press(badge.center(), false)]);
        assert!(action.is_none());
        assert!(view.is_morphing(), "点徽标后应进入放大过渡（不是瞬切）");
        assert!(!view.minimized, "放大一开始 minimized 就置回 false");
        let morph = view.morph.expect("应有过渡状态");
        assert_eq!(morph.dir, MorphDir::Restoring);
        assert_eq!(morph.started, t0, "放大从点击那一刻开始计时");
        assert_eq!(morph.from, badge, "放大从徽标矩形出发");
        // 点击帧仍画着静态徽标（起点）
        let click_card = morph_card(&out.shapes).expect("点击帧仍画徽标");
        assert!((click_card.rect.min - badge.min).length() < 0.01, "点击帧卡片还在徽标原位：{:?}", click_card.rect);
        assert_eq!(click_card.corner_radius, egui::CornerRadius::same(BADGE_RADIUS));
        assert_eq!(text_alpha(&out.shapes, "2 / 4"), Some(255));

        let d = MORPH_SECS as f64;

        // —— 0.25D：卡片从徽标向右上展开；徽标内容淡出；大窗口内容还没出现 ——
        h.now = t0 + d * 0.25;
        let out = h.frame(view, true, vec![]).1;
        let c25 = morph_card(&out.shapes).expect("0.25D 应画飞行卡片");
        let card_25 = c25.rect;
        assert!(card_25.width() > badge.width() && card_25.width() < window.width(), "宽应从徽标向大窗口展开：{:?}", card_25);
        assert!(card_25.height() > badge.height() && card_25.height() < window.height(), "高应从徽标向大窗口展开：{:?}", card_25);
        assert!(card_25.left() > badge.left() && card_25.left() < window.left(), "左边向右（大窗口方向）移动：{:?}", card_25);
        assert!(card_25.top() < badge.top() && card_25.top() > window.top(), "顶边向上移动：{:?}", card_25);
        assert!(card_25.right() > badge.right() && card_25.right() < window.right(), "右边向右展开：{:?}", card_25);
        assert!(card_25.bottom() < badge.bottom() && card_25.bottom() > window.bottom(), "底边向上收：{:?}", card_25);
        assert_eq!(c25.fill, WINDOW_FILL);
        assert_eq!(c25.fill.a(), 255, "飞行卡片必须实底不透明");
        assert_eq!(c25.stroke.color, theme::BORDER);
        let alpha_title = text_alpha(&out.shapes, "模组更新检查").expect("0.25D 徽标标题还在淡出中");
        assert!(alpha_title > 0 && alpha_title < 255, "徽标内容应已变淡：alpha={alpha_title}");
        let alpha_progress = text_alpha(&out.shapes, "2 / 4").expect("0.25D 徽标进度还在淡出中");
        assert!(alpha_progress > 0 && alpha_progress < 255, "徽标进度应已变淡：alpha={alpha_progress}");
        assert!(find_text(&out.shapes, "正在检查更新").is_empty(), "0.25D 大窗口内容还没开始淡入");
        assert_content_clipped_to(&out.shapes, card_25, content);

        // 放大途中点飞行卡片中心 / 重复点徽标旧位置 / 点大窗口旧热区：一律不生效，也不重启动画。
        assert_eq!(h.click(view, true, badge.center()), None, "放大途中重复点徽标旧位置不该再次触发");
        assert_eq!(h.click(view, true, card_25.center()), None, "放大途中点飞行卡片中心不该触发任何动作");
        assert_eq!(h.click(view, true, minimize_button_rect(window).center()), None, "放大途中点旧最小化热区无效");
        assert_eq!(h.click(view, true, cancel_button_rect(window).center()), None, "放大途中点旧取消热区无效");
        let morph = view.morph.expect("误触后过渡仍在");
        assert_eq!((morph.dir, morph.started), (MorphDir::Restoring, t0), "误触不能重启放大或切回徽标");
        assert!(!view.minimized && view.is_running());

        // —— 0.5D：徽标内容已淡尽、大窗口内容还没浮现（纯白卡片展开）；进度照常推进 ——
        view.apply_check_progress(&check_event(1, 1.0, true));
        view.apply_check_progress(&check_event(2, 0.5, false));
        h.now = t0 + d * 0.5;
        let out = h.frame(view, true, vec![]).1;
        let c50 = morph_card(&out.shapes).expect("0.5D 应画飞行卡片");
        let card_50 = c50.rect;
        assert!(card_50.width() > card_25.width() && card_50.width() < window.width(), "宽度应单调递增：{:?} -> {:?}", card_25, card_50);
        assert!(card_50.height() > card_25.height() && card_50.height() < window.height());
        assert!(card_50.left() > card_25.left() && card_50.left() < window.left(), "左边持续向右：{:?} -> {:?}", card_25, card_50);
        assert!(card_50.top() < card_25.top() && card_50.top() > window.top(), "顶边持续向上");
        assert!(card_50.right() > card_25.right() && card_50.right() < window.right(), "右边持续向右");
        assert!(card_50.bottom() < card_25.bottom() && card_50.bottom() > window.bottom(), "底边持续向上");
        assert!(texts(&out.shapes).is_empty(), "0.5D 卡片上不该有任何文字（徽标已淡尽、大窗口未出现）：{:?}", texts(&out.shapes));
        assert_eq!(shadow_blurs(&out.shapes), vec![24.0], "缓动到一半：投影模糊 24");
        assert_eq!(c50.corner_radius, egui::CornerRadius::same(15), "缓动到一半：圆角 15");
        assert_eq!(view.status_text(), "正在检查更新 · 3 / 4");
        let drawn = out
            .shapes
            .iter()
            .filter(|cs| !matches!(cs.shape, egui::epaint::Shape::Noop))
            .count();
        assert_eq!(drawn, 2, "0.5D 卡片上只剩卡片本身与它的投影两张形状（没有旧帧残留、没有文字）");

        // —— 0.75D：大窗口内容淡入（按大窗口原布局、裁切到飞行卡片内），徽标内容已消失 ——
        h.now = t0 + d * 0.75;
        let out = h.frame(view, true, vec![]).1;
        let c75 = morph_card(&out.shapes).expect("0.75D 应画飞行卡片");
        let card_75 = c75.rect;
        assert!(card_75.width() > card_50.width() && card_75.width() < window.width());
        assert!(card_75.height() > card_50.height() && card_75.height() < window.height());
        assert!(card_75.left() > card_50.left() && card_75.left() < window.left());
        assert!(card_75.top() < card_50.top() && card_75.top() > window.top());
        let status_75 = find_exact(&out.shapes, "正在检查更新 · 3 / 4");
        assert_eq!(status_75.len(), 1, "0.75D 大窗口状态行应已淡入：{:?}", texts(&out.shapes));
        let alpha_status = text_alpha(&out.shapes, "正在检查更新 · 3 / 4").unwrap();
        assert!(alpha_status > 0 && alpha_status < 255, "0.75D 大窗口内容还在淡入：alpha={alpha_status}");
        assert!(
            text_alpha(&out.shapes, "取消").is_some_and(|a| a > 0 && a < 255),
            "底栏「取消」也随大窗口内容一起淡入"
        );
        assert!(find_exact(&out.shapes, "3 / 4").is_empty(), "0.75D 徽标内容应已淡出，不能与大窗口内容叠字");
        assert_eq!(shadow_blurs(&out.shapes), vec![17.0], "0.75D 投影已接近大窗口的 32：{:?}", shadow_blurs(&out.shapes));
        assert_eq!(c75.corner_radius, egui::CornerRadius::same(14), "0.75D 圆角已回到 14（eased = 0.9375）");
        assert_content_clipped_to(&out.shapes, card_75, content);
        assert_eq!(h.click(view, true, card_75.center()), None, "0.75D 点飞行卡片中心不该触发动作");
        assert_eq!(h.click(view, true, badge.center()), None, "0.75D 点旧徽标位置不该触发动作");
        assert!(view.is_morphing() && view.morph.unwrap().started == t0 && view.morph.unwrap().dir == MorphDir::Restoring);

        // —— D：过渡结束，回到静态大窗口（位置 / 尺寸 / 圆角 / 投影 / 内容 / 交互与原来一致）——
        h.now = t0 + d + 0.001;
        let (action, out) = h.frame(view, true, vec![]);
        assert!(action.is_none());
        assert!(!view.is_morphing(), "到 D 后过渡应结束");
        assert!(!view.minimized, "到 D 后停在大窗口形态");
        let settled = morph_card(&out.shapes).expect("到 D 的同一帧就应画出静态大窗口");
        assert!(
            (settled.rect.min - window.min).length() < 0.01 && (settled.rect.size() - window.size()).length() < 0.01,
            "静态大窗口应精确落在 window_rect {window:?}：{:?}",
            settled.rect
        );
        assert_eq!(settled.corner_radius, egui::CornerRadius::same(WINDOW_RADIUS));
        assert_eq!(settled.fill, WINDOW_FILL);
        assert_eq!(settled.fill.a(), 255);
        assert_eq!(settled.stroke.color, theme::BORDER);
        assert_eq!(shadow_blurs(&out.shapes), vec![32.0], "静态大窗口恢复自己的深投影（模糊 32）");
        assert_eq!(find_exact(&out.shapes, "正在检查更新 · 3 / 4").len(), 1);
        assert_eq!(text_alpha(&out.shapes, "正在检查更新 · 3 / 4"), Some(255), "大窗口内容完全不透明");
        assert_eq!(text_alpha(&out.shapes, "取消"), Some(255));
        assert_eq!(text_alpha(&out.shapes, "模组更新检查"), Some(255), "大窗口头部标题完全不透明");
        assert!(find_exact(&out.shapes, "3 / 4").is_empty(), "大窗口里不该残留徽标进度文字");
        let row_texts = texts(&out.shapes).into_iter().filter(|(line, _)| line.ends_with(".jar")).count();
        assert!(row_texts >= 4, "列表行照常画出（至少 4 行文件名）：{:?}", texts(&out.shapes));
    }

    #[test]
    fn minimize_and_restore_cycles_can_repeat_and_controls_work_again() {
        let mut h = Harness::new();
        let content = h.screen;
        let window = window_rect(content);
        let badge = badge_rect(content, h.nav_width);
        let mut ctrl = TaskController::default();
        let (generation, _token) = ctrl.begin_check(vec!["a.jar".into(), "b.jar".into(), "c.jar".into()]);
        ctrl.on_scan_progress(generation, &check_event(0, 1.0, true));
        let view = ctrl.view_mut().unwrap();
        let _ = h.warm(view, true);
        h.now = 10.2;
        let _ = h.frame(view, true, vec![]);
        let min_btn = minimize_button_rect(window);
        let d = MORPH_SECS as f64;
        for round in 1..=2 {
            // —— 大窗口 → 徽标 ——
            assert!(!view.minimized && !view.is_morphing(), "第 {round} 轮开始应停在静态大窗口");
            let _ = h.click(view, true, min_btn.center());
            assert!(view.is_morphing(), "第 {round} 轮：点箭头应开始缩小过渡");
            let started = view.morph.unwrap().started;
            assert_eq!(view.morph.unwrap().dir, MorphDir::Minimizing);
            let _ = h.frame(view, true, vec![]);
            // 过渡途中乱点旧热区 / 重复点箭头：都不生效、不重启动画
            assert_eq!(h.click(view, true, cancel_button_rect(window).center()), None, "第 {round} 轮：缩小途中点旧取消热区无效");
            assert_eq!(h.click(view, true, min_btn.center()), None, "第 {round} 轮：缩小途中重复点箭头无效");
            assert_eq!(h.click(view, true, badge.center()), None, "第 {round} 轮：缩小途中点徽标落点无效");
            assert!(
                view.is_morphing() && view.morph.unwrap().started == started && view.morph.unwrap().dir == MorphDir::Minimizing,
                "第 {round} 轮：误触不能重启动画或改变方向"
            );
            // 走到终点：静态徽标
            h.now = started + d + 0.001;
            let out = h.frame(view, true, vec![]).1;
            assert!(view.minimized && !view.is_morphing(), "第 {round} 轮：到 D 后停在静态徽标");
            let card = morph_card(&out.shapes).expect("第 {round} 轮：应画静态徽标");
            assert!(
                (card.rect.min - badge.min).length() < 0.01 && (card.rect.size() - badge.size()).length() < 0.01,
                "第 {round} 轮：静态徽标 rect 精确：{:?} vs {badge:?}",
                card.rect
            );
            assert_eq!(card.corner_radius, egui::CornerRadius::same(BADGE_RADIUS));
            assert_eq!(find_exact(&out.shapes, "模组更新检查").len(), 1);
            assert_eq!(find_exact(&out.shapes, "2 / 3").len(), 1);
            assert!(find_text(&out.shapes, "正在检查更新").is_empty());

            // —— 徽标 → 大窗口 ——
            h.now += 0.05;
            let _ = h.frame(view, true, vec![]);
            let _ = h.click(view, true, badge.center());
            assert!(view.is_morphing() && !view.minimized, "第 {round} 轮：点徽标应开始放大过渡");
            let started = view.morph.unwrap().started;
            assert_eq!(view.morph.unwrap().dir, MorphDir::Restoring);
            let _ = h.frame(view, true, vec![]);
            // 放大途中再点徽标 / 卡片中心 / 大窗口旧热区：都不生效、不重启动画
            assert_eq!(h.click(view, true, badge.center()), None, "第 {round} 轮：放大途中重复点徽标无效");
            assert_eq!(h.click(view, true, window.center()), None, "第 {round} 轮：放大途中点飞行卡片中心无效");
            assert_eq!(h.click(view, true, min_btn.center()), None, "第 {round} 轮：放大途中点旧最小化热区无效");
            assert_eq!(h.click(view, true, cancel_button_rect(window).center()), None, "第 {round} 轮：放大途中点旧取消热区无效");
            assert!(
                view.is_morphing()
                    && view.morph.unwrap().started == started
                    && view.morph.unwrap().dir == MorphDir::Restoring
                    && !view.minimized,
                "第 {round} 轮：误触不能重启放大或切回徽标"
            );
            // 走到终点：静态大窗口
            h.now = started + d + 0.001;
            let out = h.frame(view, true, vec![]).1;
            assert!(!view.minimized && !view.is_morphing(), "第 {round} 轮：到 D 后回到静态大窗口");
            let card = morph_card(&out.shapes).expect("第 {round} 轮：应画静态大窗口");
            assert!(
                (card.rect.min - window.min).length() < 0.01 && (card.rect.size() - window.size()).length() < 0.01,
                "第 {round} 轮：静态大窗口 rect 精确：{:?} vs {window:?}",
                card.rect
            );
            assert_eq!(card.corner_radius, egui::CornerRadius::same(WINDOW_RADIUS));
            assert_eq!(shadow_blurs(&out.shapes), vec![32.0], "第 {round} 轮：静态大窗口的投影恢复为模糊 32");
            assert_eq!(find_exact(&out.shapes, "正在检查更新 · 2 / 3").len(), 1);
            assert_eq!(text_alpha(&out.shapes, "正在检查更新 · 2 / 3"), Some(255));
            assert_eq!(text_alpha(&out.shapes, "取消"), Some(255));
            assert!(find_exact(&out.shapes, "2 / 3").is_empty(), "第 {round} 轮：大窗口里不该残留徽标进度文字");
            assert!(find_exact(&out.shapes, "a.jar").len() == 1, "第 {round} 轮：列表行照常画出");
            h.now += 0.05;
            let _ = h.frame(view, true, vec![]);
        }
        // 两个来回之后，静态大窗口的控件照常可点：取消键返回 Cancel。
        let action = h.click(view, true, cancel_button_rect(window).center());
        assert_eq!(action, Some(TaskAction::Cancel), "反复变形之后「取消」按钮仍可点");
        assert_eq!(ctrl.cancel(), CancelOutcome::Cancelled(TaskKind::Check), "控制器照常取消任务");
        assert!(!ctrl.is_active());
    }

    #[test]
    fn without_animation_the_switch_is_instant_and_disabling_mid_morph_lands_immediately() {
        let mut h = Harness::new();
        let content = h.screen;
        let window = window_rect(content);
        let badge = badge_rect(content, h.nav_width);
        let mut view = TaskView::check(5, vec!["a.jar".into(), "b.jar".into(), "c.jar".into()]);
        view.apply_check_progress(&check_event(0, 1.0, true));
        let _ = h.warm(&mut view, false);
        let min_btn = minimize_button_rect(window);

        // 关动画：点箭头当帧就落到徽标，不进入过渡、不需要等待时间。
        let action = h.click(&mut view, false, min_btn.center());
        assert_eq!(action, None);
        assert!(view.minimized, "关动画：点箭头立即 minimized");
        assert!(!view.is_morphing(), "关动画：不产生过渡状态");
        let _ = h.frame(&mut view, false, vec![]); // 徽标 Area 首次出现的 sizing pass（原有行为）
        let out = h.frame(&mut view, false, vec![]).1;
        let card = morph_card(&out.shapes).expect("关动画：立即画出静态徽标");
        assert!(
            (card.rect.min - badge.min).length() < 0.01 && (card.rect.size() - badge.size()).length() < 0.01,
            "关动画：立即是精确徽标矩形：{:?} vs {badge:?}",
            card.rect
        );
        assert_eq!(card.corner_radius, egui::CornerRadius::same(BADGE_RADIUS));
        assert_eq!(shadow_blurs(&out.shapes), vec![16.0]);
        assert_eq!(find_exact(&out.shapes, "2 / 3").len(), 1);
        assert_eq!(text_alpha(&out.shapes, "2 / 3"), Some(255));
        assert!(find_text(&out.shapes, "正在检查更新").is_empty());

        // 关动画：点徽标立即回到完整大窗口。
        let action = h.click(&mut view, false, badge.center());
        assert_eq!(action, None);
        assert!(!view.minimized && !view.is_morphing(), "关动画：点徽标立即回到大窗口");
        let out = h.frame(&mut view, false, vec![]).1;
        let card = morph_card(&out.shapes).expect("关动画：立即画出静态大窗口");
        assert!(
            (card.rect.min - window.min).length() < 0.01 && (card.rect.size() - window.size()).length() < 0.01,
            "关动画：立即是精确大窗口矩形：{:?} vs {window:?}",
            card.rect
        );
        assert_eq!(card.corner_radius, egui::CornerRadius::same(WINDOW_RADIUS));
        assert_eq!(find_exact(&out.shapes, "正在检查更新 · 2 / 3").len(), 1);
        assert_eq!(text_alpha(&out.shapes, "正在检查更新 · 2 / 3"), Some(255));

        // 过渡途中把界面动画关掉：下一帧直接落到目标形态，不再等剩余时间。
        h.now = 10.2;
        let _ = h.frame(&mut view, true, vec![]);
        let _ = h.frame(&mut view, true, vec![]);
        let _ = h.click(&mut view, true, min_btn.center());
        assert!(view.is_morphing() && !view.minimized);
        h.now += 0.08;
        let out = h.frame(&mut view, true, vec![]).1;
        assert!(view.is_morphing() && !view.minimized, "开着动画时仍在缩小途中");
        let mid = morph_card(&out.shapes).expect("缩小途中的飞行卡片");
        assert!(mid.rect.width() < window.width() && mid.rect.width() > badge.width());
        let out = h.frame(&mut view, false, vec![]).1; // 这一帧起关掉动画
        assert!(!view.is_morphing() && view.minimized, "缩小途中关动画：立即落到徽标形态");
        let card = morph_card(&out.shapes).expect("关动画后这一帧就是静态徽标（预热过，不用再等 sizing pass）");
        assert!(
            (card.rect.min - badge.min).length() < 0.01 && (card.rect.size() - badge.size()).length() < 0.01,
            "关动画后立即是精确徽标矩形：{:?} vs {badge:?}",
            card.rect
        );
        assert_eq!(find_exact(&out.shapes, "2 / 3").len(), 1);
        assert_eq!(text_alpha(&out.shapes, "2 / 3"), Some(255));
        assert!(find_text(&out.shapes, "正在检查更新").is_empty());

        // 反过来：从徽标开着动画出发，途中关动画 → 立即回到大窗口。
        h.now += 0.05;
        let _ = h.frame(&mut view, false, vec![]);
        let _ = h.click(&mut view, true, badge.center());
        assert!(view.is_morphing() && !view.minimized, "开着动画：点徽标进入放大过渡");
        h.now += 0.08;
        let out = h.frame(&mut view, true, vec![]).1;
        let mid = morph_card(&out.shapes).expect("放大途中的飞行卡片");
        assert!(mid.rect.width() > badge.width() && mid.rect.width() < window.width());
        let out = h.frame(&mut view, false, vec![]).1;
        assert!(!view.is_morphing() && !view.minimized, "放大途中关动画：立即回到大窗口形态");
        let card = morph_card(&out.shapes).expect("关动画后这一帧就是静态大窗口");
        assert!(
            (card.rect.min - window.min).length() < 0.01 && (card.rect.size() - window.size()).length() < 0.01,
            "关动画后立即是精确大窗口矩形：{:?} vs {window:?}",
            card.rect
        );
        assert_eq!(find_exact(&out.shapes, "正在检查更新 · 2 / 3").len(), 1);
        assert_eq!(text_alpha(&out.shapes, "正在检查更新 · 2 / 3"), Some(255));
    }

    #[test]
    fn morph_curves_are_symmetric_bounded_and_hit_both_endpoints() {
        // 时长选在 0.24–0.30s 之间。
        assert!((0.24..=0.30).contains(&MORPH_SECS), "MORPH_SECS = {MORPH_SECS}");
        // cubic ease-in-out：两端 0 / 1、中点 0.5、关于中点中心对称、严格递增、两端速度为零。
        assert_eq!(morph_ease(0.0), 0.0);
        assert_eq!(morph_ease(1.0), 1.0);
        assert_eq!(morph_ease(0.5), 0.5);
        assert_eq!(morph_ease(-1.0), 0.0, "越界夹取");
        assert_eq!(morph_ease(2.0), 1.0);
        let mut prev = 0.0_f32;
        for i in 1..1000 {
            let p = i as f32 / 1000.0;
            let e = morph_ease(p);
            assert!(e > prev, "ease 应严格递增：p={p} e={e} prev={prev}");
            prev = e;
            assert!(
                (morph_ease(p) + morph_ease(1.0 - p) - 1.0).abs() < 1e-5,
                "ease(p) + ease(1-p) = 1（缩小与放大的轨迹互为镜像）：p={p}"
            );
        }
        assert!(morph_ease(0.02) < 0.02, "起步比线性慢（两端缓）：{}", morph_ease(0.02));
        assert!(1.0 - morph_ease(0.98) < 0.02, "收尾比线性慢（两端缓）：{}", morph_ease(0.98));
        assert!(morph_ease(0.52) > 0.52, "过了中点比线性快（后半段先快后慢地刹停）");

        // 内容交叉淡化：旧内容在 0→0.30 平滑淡出，新内容在 0.50→1.0 平滑淡入，两段不重叠。
        assert_eq!(morph_fade_out(0.0), 1.0);
        assert_eq!(morph_fade_out(MORPH_FADE_OUT_END), 0.0);
        assert_eq!(morph_fade_out(0.5), 0.0);
        assert_eq!(morph_fade_in(0.0), 0.0);
        assert_eq!(morph_fade_in(MORPH_FADE_IN_START), 0.0);
        assert_eq!(morph_fade_in(1.0), 1.0);
        let mut prev_out = 1.0_f32;
        let mut prev_in = 0.0_f32;
        for i in 0..=1000 {
            let p = i as f32 / 1000.0;
            let out = morph_fade_out(p);
            let inn = morph_fade_in(p);
            assert!(out <= prev_out + 1e-6 && inn >= prev_in - 1e-6, "淡出单调不增、淡入单调不减：p={p}");
            assert!(out * inn < 1e-6, "旧内容与新内容从不同时可见（不叠字）：p={p} out={out} in={inn}");
            prev_out = out;
            prev_in = inn;
        }
        assert!(morph_fade_out(0.15) > 0.0 && morph_fade_out(0.15) < 1.0);
        assert!(morph_fade_in(0.75) > 0.0 && morph_fade_in(0.75) < 1.0);

        // 矩形插值：两端精确、中间严格介于、每个方向单调。
        let content = screen(900.0, 620.0);
        let window = window_rect(content);
        let badge = badge_rect(content, 178.0);
        assert_eq!(lerp_rect(window, badge, 0.0), window);
        assert_eq!(lerp_rect(window, badge, 1.0), badge);
        assert_eq!(lerp_rect(badge, window, 0.0), badge);
        assert_eq!(lerp_rect(badge, window, 1.0), window);
        let mut prev = window;
        for i in 1..100 {
            let e = i as f32 / 100.0;
            let r = lerp_rect(window, badge, e);
            assert!(r.width() < prev.width() && r.width() > badge.width(), "宽递减：{r:?}");
            assert!(r.height() < prev.height() && r.height() > badge.height(), "高递减：{r:?}");
            assert!(r.left() < prev.left() && r.left() > badge.left(), "左边向左：{r:?}");
            assert!(r.bottom() > prev.bottom() && r.bottom() < badge.bottom(), "底边向下：{r:?}");
            assert!(r.right() < prev.right() && r.right() > badge.right(), "右边向左：{r:?}");
            assert!(r.top() > prev.top() && r.top() < badge.top(), "顶边向下：{r:?}");
            assert!(content.contains_rect(r), "插值中的矩形始终在内容区内：{r:?}");
            prev = r;
        }
        // 圆角 16 → 14、投影（模糊 32 / 偏移 10 / 黑 30）→（16 / 4 / 24）按缓动插值。
        assert_eq!(lerp_radius(WINDOW_RADIUS, BADGE_RADIUS, 0.0), egui::CornerRadius::same(16));
        assert_eq!(lerp_radius(WINDOW_RADIUS, BADGE_RADIUS, 0.5), egui::CornerRadius::same(15));
        assert_eq!(lerp_radius(WINDOW_RADIUS, BADGE_RADIUS, 1.0), egui::CornerRadius::same(14));
        assert_eq!(lerp_shadow(WINDOW_SHADOW, BADGE_SHADOW, 0.0), WINDOW_SHADOW);
        assert_eq!(lerp_shadow(WINDOW_SHADOW, BADGE_SHADOW, 1.0), BADGE_SHADOW);
        let mid = lerp_shadow(WINDOW_SHADOW, BADGE_SHADOW, 0.5);
        assert_eq!(mid.offset, [0, 7]);
        assert_eq!(mid.blur, 24);
        assert_eq!(mid.spread, 0);
        assert_eq!(mid.color.a(), 27);

        // 进度：开始前为 0、到 MORPH_SECS 为 1、之后夹在 1。
        let m = Morph {
            dir: MorphDir::Minimizing,
            started: 5.0,
            from: window,
        };
        assert_eq!(m.progress(4.9), 0.0);
        assert_eq!(m.progress(5.0), 0.0);
        assert!((m.progress(5.0 + MORPH_SECS as f64 * 0.5) - 0.5).abs() < 1e-5);
        assert_eq!(m.progress(5.0 + MORPH_SECS as f64), 1.0);
        assert_eq!(m.progress(99.0), 1.0);
        // 缩小目标随左栏宽度走：178 → 154 宽、146 → 122 宽。
        assert_eq!(m.target(content, 178.0), badge);
        let narrow = badge_rect(content, 146.0);
        assert!((narrow.width() - 122.0).abs() < 0.01);
        assert_eq!(m.target(content, 146.0), narrow);
        // 放大目标是大窗口，与左栏宽度无关。
        let r = Morph {
            dir: MorphDir::Restoring,
            started: 5.0,
            from: badge,
        };
        assert_eq!(r.target(content, 146.0), window);
        assert_eq!(r.target(content, 178.0), window);
    }

    #[test]
    fn completion_and_hold_expiry_during_a_morph_settle_cleanly() {
        let window = window_rect(screen(900.0, 620.0));
        let badge = badge_rect(screen(900.0, 620.0), 178.0);
        let min_btn = minimize_button_rect(window);
        let d = MORPH_SECS as f64;

        // (a) 缩小途中后台报完成：结果照收、卡片继续飞到徽标并展示完成态，停留到期返回 Close。
        let mut h = Harness::new();
        let mut ctrl = TaskController::default();
        let (g, _t) = ctrl.begin_check(vec!["a.jar".into(), "b.jar".into(), "c.jar".into()]);
        ctrl.on_scan_progress(g, &check_event(0, 1.0, true));
        {
            let view = ctrl.view_mut().unwrap();
            let _ = h.warm(view, true);
            h.now = 10.2;
            let _ = h.frame(view, true, vec![]);
            let _ = h.click(view, true, min_btn.center());
            assert!(view.is_morphing() && !view.minimized && !view.is_finishing());
        }
        let started = ctrl.view_mut().unwrap().morph.unwrap().started;
        h.now = started + d * 0.4;
        {
            let view = ctrl.view_mut().unwrap();
            let _ = h.frame(view, true, vec![]);
        }
        assert!(ctrl.accept_updates(g), "缩小途中完成：结果照常收下（此刻还没停在徽标，minimized 为 false）");
        assert!(ctrl.is_active(), "视图保留：卡片继续飞到徽标并展示完成态");
        let hold_start = h.now;
        {
            let view = ctrl.view_mut().unwrap();
            assert!(view.is_finishing() && view.is_morphing() && !view.minimized, "进入完成停留，过渡继续");
            assert_eq!(view.status_text(), "检查完成 · 3 / 3");
            let _ = h.frame(view, true, vec![]);
            h.now = started + d + 0.01;
            let (action, out) = h.frame(view, true, vec![]);
            assert!(action.is_none(), "完成停留期内不该收起：{action:?}");
            assert!(view.minimized && !view.is_morphing(), "过渡走完停在徽标形态");
            let card = morph_card(&out.shapes).expect("应画静态徽标");
            assert!(
                (card.rect.min - badge.min).length() < 0.01 && (card.rect.size() - badge.size()).length() < 0.01,
                "静态徽标 rect 精确：{:?} vs {badge:?}",
                card.rect
            );
            assert_eq!(find_exact(&out.shapes, "3 / 3").len(), 1, "徽标显示完成进度");
            assert_eq!(text_alpha(&out.shapes, "3 / 3"), Some(255));
            assert!(find_text(&out.shapes, "正在检查更新").is_empty(), "完成态徽标不再显示进行中的状态行");
            h.now = hold_start + COMPLETION_HOLD_SECS as f64 + 0.001;
            let (action, out) = h.frame(view, true, vec![]);
            assert_eq!(action, Some(TaskAction::Close), "徽标上的完成停留到期应返回 Close");
            assert!(morph_card(&out.shapes).is_none() && texts(&out.shapes).is_empty(), "返回 Close 后不再画任务窗口 / 徽标");
        }
        ctrl.close();
        assert!(!ctrl.is_active(), "Close 之后视图收起，不残留徽标");

        // (b) 完成停留已在进行、卡片还在飞向徽标途中就到期：draw 返回 Close，不卡在过渡里。
        let mut h = Harness::new();
        let mut view = TaskView::check(9, vec!["a.jar".into(), "b.jar".into()]);
        view.apply_check_progress(&check_event(0, 1.0, true));
        view.apply_check_progress(&check_event(1, 1.0, true));
        let _ = h.warm(&mut view, true);
        h.now = 10.2;
        let _ = h.frame(&mut view, true, vec![]);
        view.finish();
        let _ = h.frame(&mut view, true, vec![]); // finish_started = 10.2 → 完成停留到 10.95
        h.now = 10.8;
        let _ = h.frame(&mut view, true, vec![]);
        let _ = h.click(&mut view, true, min_btn.center()); // 10.80 点箭头：过渡 10.80 → 11.08
        assert!(view.is_morphing() && view.is_finishing());
        h.now = 10.9;
        let (action, out) = h.frame(&mut view, true, vec![]);
        assert!(action.is_none(), "10.90 还在停留期内、过渡中");
        assert!(view.is_morphing());
        let card = morph_card(&out.shapes).expect("过渡中仍画飞行卡片");
        assert!(
            card.rect.width() > BADGE_MAX_W && card.rect.width() < WINDOW_W,
            "10.90 卡片介于徽标与大窗口之间：{:?}",
            card.rect
        );
        h.now = 10.96; // 完成停留（10.95）到期，过渡（11.08）还没走完
        let (action, out) = h.frame(&mut view, true, vec![]);
        assert_eq!(action, Some(TaskAction::Close), "过渡途中完成停留到期：返回 Close");
        assert!(morph_card(&out.shapes).is_none() && texts(&out.shapes).is_empty(), "到期后不再画任何东西");

        // (c) 放大途中后台报完成：结果照收、卡片继续展开成大窗口并展示完成态，停留到期返回 Close。
        let mut h = Harness::new();
        let mut ctrl = TaskController::default();
        let (g, _t) = ctrl.begin_check(vec!["a.jar".into(), "b.jar".into()]);
        ctrl.on_scan_progress(g, &check_event(0, 1.0, true));
        {
            let view = ctrl.view_mut().unwrap();
            let _ = h.warm(view, true);
            h.now = 10.2;
            let _ = h.frame(view, true, vec![]);
            view.minimized = true; // 等同：此前已最小化停在徽标
            let _ = h.frame(view, true, vec![]); // 徽标 Area sizing pass
            let _ = h.frame(view, true, vec![]);
            let _ = h.click(view, true, badge.center());
            assert!(view.is_morphing() && !view.minimized && !view.is_finishing());
        }
        let started = ctrl.view_mut().unwrap().morph.unwrap().started;
        h.now = started + d * 0.4;
        {
            let view = ctrl.view_mut().unwrap();
            let _ = h.frame(view, true, vec![]);
        }
        assert!(ctrl.accept_updates(g), "放大途中完成：结果照收（minimized 已置回 false）");
        assert!(ctrl.is_active(), "视图保留：卡片继续展开成大窗口并展示完成态");
        let hold_start = h.now;
        {
            let view = ctrl.view_mut().unwrap();
            assert!(view.is_finishing() && view.is_morphing() && !view.minimized);
            let _ = h.frame(view, true, vec![]);
            h.now = started + d + 0.01;
            let (action, out) = h.frame(view, true, vec![]);
            assert!(action.is_none(), "完成停留期内不该收起：{action:?}");
            assert!(!view.is_morphing() && !view.minimized, "过渡走完回到静态大窗口");
            let card = morph_card(&out.shapes).expect("应画静态大窗口");
            assert!(
                (card.rect.min - window.min).length() < 0.01 && (card.rect.size() - window.size()).length() < 0.01,
                "静态大窗口 rect 精确：{:?} vs {window:?}",
                card.rect
            );
            assert_eq!(find_exact(&out.shapes, "检查完成 · 2 / 2").len(), 1, "大窗口展示完成态");
            assert_eq!(text_alpha(&out.shapes, "检查完成 · 2 / 2"), Some(255));
            assert_eq!(text_alpha(&out.shapes, "关闭"), Some(255), "底栏按钮换成薄荷实心「关闭」");
            assert!(find_exact(&out.shapes, "取消").is_empty());
            h.now = hold_start + COMPLETION_HOLD_SECS as f64 + 0.001;
            let (action, out) = h.frame(view, true, vec![]);
            assert_eq!(action, Some(TaskAction::Close), "大窗口上的完成停留到期返回 Close");
            assert!(texts(&out.shapes).is_empty());
        }
        ctrl.close();
        assert!(!ctrl.is_active());
    }

    #[test]
    fn scroll_position_and_follow_state_survive_the_morph() {
        let names: Vec<String> = (0..34).map(|i| format!("mod-{i:02}-fabric-26.3.jar")).collect();
        let mut view = TaskView::check(1, names.clone());
        let mut h = Harness::new();
        let window = window_rect(h.screen);
        let list = list_rect(window);
        let badge = badge_rect(h.screen, h.nav_width);
        let _ = h.warm(&mut view, true);
        h.now = 10.2;
        let _ = h.frame(&mut view, true, vec![]);
        for i in 0..8 {
            view.apply_check_progress(&check_event(i, 1.0, true));
        }
        view.apply_check_progress(&check_event(8, 0.4, false));
        let mut out = h.frame(&mut view, true, vec![]).1;
        for _ in 0..8 {
            let active = find_exact(&out.shapes, &names[8]);
            if active.len() == 1 && list.contains_rect(active[0]) {
                break;
            }
            h.now += 1.0 / 60.0;
            out = h.frame(&mut view, true, vec![]).1;
        }
        assert!(view.follow_active, "默认跟随：活动行第 9 行在视口里");
        // 用户滚轮向下滚：接管滚动。
        let out = h.wheel(&mut view, true, list.center(), -4.0, 3);
        assert!(!view.follow_active, "滚轮后停止自动跟随");
        let user_view = visible_rows(&out.shapes, list, &names);
        assert!(user_view[0] > 8, "用户滚到了活动行之后：{user_view:?}");
        let user_top = find_exact(&out.shapes, &names[user_view[0]])[0].top();

        // 缩小 → 徽标：过渡开头大窗口内容仍按原布局、用户滚到的位置绘制；follow_active 不重置。
        let min_btn = minimize_button_rect(window);
        let _ = h.click(&mut view, true, min_btn.center());
        let started = view.morph.unwrap().started;
        assert!(!view.follow_active);
        h.now = started + MORPH_SECS as f64 * 0.25;
        let out = h.frame(&mut view, true, vec![]).1;
        assert_eq!(
            find_exact(&out.shapes, &names[user_view[0]]).len(),
            1,
            "过渡开头列表仍按用户滚到的位置画（首行 {}）：{:?}",
            user_view[0],
            visible_rows(&out.shapes, list, &names)
        );
        assert!(!view.follow_active, "过渡不重置 follow_active");
        // 过渡途中活动行继续推进到 14：用户已接管滚动，仍不追。
        for i in 8..14 {
            view.apply_check_progress(&check_event(i, 1.0, true));
        }
        view.apply_check_progress(&check_event(14, 0.5, false));
        h.now = started + MORPH_SECS as f64 + 0.001;
        let out = h.frame(&mut view, true, vec![]).1;
        assert!(view.minimized && !view.is_morphing());
        let card = morph_card(&out.shapes).expect("静态徽标");
        assert!((card.rect.min - badge.min).length() < 0.01);
        assert_eq!(find_exact(&out.shapes, "15 / 34").len(), 1, "徽标进度按最新进度显示");
        assert!(!view.follow_active);

        // 放大回大窗口：列表回到用户滚动后的位置，follow_active 仍为 false，活动行不被抢回。
        h.now += 0.1;
        let _ = h.frame(&mut view, true, vec![]);
        let _ = h.click(&mut view, true, badge.center());
        assert!(view.is_morphing() && !view.minimized);
        let started = view.morph.unwrap().started;
        h.now = started + MORPH_SECS as f64 * 0.25;
        let out = h.frame(&mut view, true, vec![]).1;
        let card = morph_card(&out.shapes).expect("放大途中的飞行卡片");
        assert!(card.rect.width() > badge.width() && card.rect.width() < window.width());
        h.now = started + MORPH_SECS as f64 + 0.001;
        let mut out = h.frame(&mut view, true, vec![]).1;
        for _ in 0..4 {
            h.now += 1.0 / 60.0;
            out = h.frame(&mut view, true, vec![]).1;
        }
        assert!(!view.is_morphing() && !view.minimized);
        assert!(!view.follow_active, "经过缩小 → 放大，用户接管滚动的状态保留");
        let after = visible_rows(&out.shapes, list, &names);
        assert_eq!(after, user_view, "恢复后列表仍停在用户滚到的位置（ScrollArea 状态跨过渡连续）：{user_view:?} -> {after:?}");
        assert!(
            (find_exact(&out.shapes, &names[user_view[0]])[0].top() - user_top).abs() < 0.5,
            "恢复后首行 y 不变：{:?} vs {user_top}",
            find_exact(&out.shapes, &names[user_view[0]])[0]
        );
        // 恢复成静态大窗口之后，活动行再往前推进到第 25 行（早已滚出视口）：列表仍停在用户滚到的位置。
        for i in 14..24 {
            view.apply_check_progress(&check_event(i, 1.0, true));
        }
        view.apply_check_progress(&check_event(24, 0.3, false));
        for _ in 0..6 {
            h.now += 1.0 / 60.0;
            out = h.frame(&mut view, true, vec![]).1;
        }
        assert!(!view.follow_active);
        let held = visible_rows(&out.shapes, list, &names);
        assert_eq!(held, user_view, "恢复后活动行继续推进，列表仍停在用户位置，不被拉回：{user_view:?} -> {held:?}");
        assert!(!held.contains(&24), "活动行第 25 行在视口外：{held:?}");
        assert_eq!(view.status_text(), "正在检查更新 · 25 / 34");
    }

    #[test]
    fn the_flying_card_keeps_pointer_input_from_reaching_the_page_behind_it() {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        let screen = screen(900.0, 620.0);
        let window = window_rect(screen);
        let min_btn = minimize_button_rect(window);
        // 大窗口左下部的底栏空白处；缩小到一半时仍在飞行卡片之内。
        let bg_pos = egui::pos2(300.0, 450.0);
        let mut view = TaskView::check(1, vec!["a.jar".into(), "b.jar".into()]);
        view.apply_check_progress(&check_event(0, 1.0, true));
        let bg_clicks = std::cell::Cell::new(0usize);
        let run = |now: f64,
                   view: &mut TaskView,
                   animate: bool,
                   events: Vec<egui::Event>|
         -> (Option<TaskAction>, egui::FullOutput) {
            let mut action = None;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(now),
                    events,
                    ..Default::default()
                },
                |ui| {
                    // 底层管理页上的一枚按钮，正好在 bg_pos。
                    let resp = ui.put(
                        egui::Rect::from_center_size(bg_pos, egui::vec2(120.0, 40.0)),
                        egui::Button::new("底下的按钮"),
                    );
                    if resp.clicked() {
                        bg_clicks.set(bg_clicks.get() + 1);
                    }
                    action = draw(ui.ctx(), view, animate, 178.0);
                },
            );
            out.textures_delta.clear();
            (action, out)
        };
        let click_bg = |now: f64, view: &mut TaskView, animate: bool| -> Option<TaskAction> {
            let _ = run(now, view, animate, vec![]);
            let _ = run(now, view, animate, vec![]);
            let _ = run(now, view, animate, vec![egui::Event::PointerMoved(bg_pos)]);
            let _ = run(now, view, animate, vec![press(bg_pos, true)]);
            run(now, view, animate, vec![press(bg_pos, false)]).0
        };

        // 静止大窗口：窗口盖在按钮上面，点击落在任务窗口上，不会点到背后的按钮。
        let _ = run(10.0, &mut view, true, vec![]);
        let _ = run(10.0, &mut view, true, vec![]);
        let _ = run(10.2, &mut view, true, vec![]);
        assert_eq!(click_bg(10.2, &mut view, true), None, "大窗口中心是列表 / 底栏空白，不触发任务动作");
        assert_eq!(bg_clicks.get(), 0, "静止大窗口挡住背后的按钮：点不到");

        // 缩小到一半：飞行卡片盖住 bg_pos，点击被卡片挡住，不会穿透到背后的按钮。
        let _ = run(10.2, &mut view, true, vec![]);
        let _ = run(10.2, &mut view, true, vec![egui::Event::PointerMoved(min_btn.center())]);
        let _ = run(10.2, &mut view, true, vec![press(min_btn.center(), true)]);
        let _ = run(10.2, &mut view, true, vec![press(min_btn.center(), false)]);
        assert!(view.is_morphing(), "点箭头后进入缩小过渡");
        let started = view.morph.unwrap().started;
        let mid = started + MORPH_SECS as f64 * 0.5;
        let out = run(mid, &mut view, true, vec![]).1;
        let card = morph_card(&out.shapes).expect("0.5D 飞行卡片");
        assert!(card.rect.contains(bg_pos), "0.5D 飞行卡片应盖住背景按钮的位置：{:?}", card.rect);
        assert_eq!(click_bg(mid, &mut view, true), None);
        assert_eq!(bg_clicks.get(), 0, "飞行中的卡片挡住背后的按钮：过渡期间点卡片不会穿透到管理页");
        assert!(
            view.is_morphing() && view.morph.unwrap().started == started,
            "点飞行卡片不改变过渡状态（不重启、不取消）"
        );

        // 卡片飞走之后（0.9D，卡片已缩到左下角附近），原来那个位置的点击才落回管理页的按钮上：
        // 说明上面的“点不到”确实是飞行卡片挡住的，而不是按钮本身失效。
        let late = started + MORPH_SECS as f64 * 0.9;
        let out = run(late, &mut view, true, vec![]).1;
        let card = morph_card(&out.shapes).expect("0.9D 飞行卡片");
        assert!(!card.rect.contains(bg_pos), "0.9D 卡片已离开背景按钮的位置：{:?}", card.rect);
        let _ = click_bg(late, &mut view, true);
        assert_eq!(bg_clicks.get(), 1, "卡片飞走后，那个位置重新属于底下的管理页按钮");
        assert!(view.is_morphing(), "背景按钮被点不影响任务过渡");
    }


    // ———————————————————— 模组下载（TaskKind::Download） ————————————————————

    #[test]
    fn download_task_opens_minimized_as_a_badge_and_expands_to_the_task_window() {
        let mut h = Harness::new();
        let mut ctrl = TaskController::default();
        let files = vec![
            TaskFile {
                filename: "[钠]sodium-0.6.13.jar".into(),
                total_bytes: Some(1000),
            },
            TaskFile {
                filename: "[锂]lithium-0.15.jar".into(),
                total_bytes: Some(2000),
            },
        ];
        let (generation, token) = ctrl.begin_download(files);
        assert!(!token.is_cancelled());
        assert_eq!(ctrl.kind(), Some(TaskKind::Download));
        assert!(ctrl.is_running());
        {
            let view = ctrl.view.as_ref().unwrap();
            assert_eq!(view.kind(), TaskKind::Download);
            assert!(view.minimized, "模组下载默认缩在左下角徽标，不闪大窗口");
            assert_eq!(view.title(), "模组下载");
            assert_eq!(view.status_text(), "正在下载模组 · 1 / 2");
            assert_eq!(view.badge_text(), "模组下载 · 1 / 2");
            assert_eq!(view.speed_text(10.0), "0 B/s");
            assert!(!view.is_finishing());
            assert_eq!(view.rows.len(), 2);
        }

        // 第一帧起画的就是左下角徽标（154×56）：标题「模组下载」+「1 / 2」；没有大窗口。
        let out = {
            let view = ctrl.view_mut().unwrap();
            h.warm(view, false)
        };
        let badge = badge_rect(h.screen, h.nav_width);
        assert!(h.screen.contains_rect(badge));
        let badge_card = find_card(&out.shapes, badge.width(), BADGE_H).expect("应画出左下角徽标底框");
        assert!(
            (badge_card.min - badge.min).length() < 1.0,
            "徽标应贴在启动器窗口左下角：{badge_card:?} vs {badge:?}"
        );
        assert_eq!(find_exact(&out.shapes, "模组下载").len(), 1, "徽标第一行应为标题「模组下载」");
        assert_eq!(find_exact(&out.shapes, "1 / 2").len(), 1, "徽标第二行应为进度「1 / 2」");
        assert!(find_card(&out.shapes, WINDOW_W, WINDOW_H).is_none(), "默认最小化：不该画大窗口");
        assert!(find_exact(&out.shapes, "取消").is_empty(), "默认最小化：不该画大窗口的取消键");
        assert!(
            find_text(&out.shapes, "正在下载模组").is_empty(),
            "默认最小化：大窗口的状态行不该出现"
        );

        // 点徽标 → 展开成与更新同款的大窗口（动画关：瞬切）
        {
            let view = ctrl.view_mut().unwrap();
            let _ = h.click(view, false, badge.center());
            assert!(!view.minimized, "点徽标应展开成大窗口");
            assert!(!view.is_morphing(), "关动画时直接切到终态");
        }
        let out = {
            let view = ctrl.view_mut().unwrap();
            h.warm(view, false)
        };
        let window = window_rect(h.screen);
        assert_eq!(window.width(), WINDOW_W);
        assert_eq!(window.height(), WINDOW_H);
        assert!(h.screen.contains_rect(window), "900×620 下大窗口应完整显示、不溢出");
        assert!((window.center().x - h.screen.center().x).abs() < 0.01, "大窗口水平居中");
        let card = find_card(&out.shapes, WINDOW_W, WINDOW_H).expect("展开后应画出大窗口底框");
        assert!((card.min - window.min).length() < 1.0, "大窗口应落在 window_rect：{card:?} vs {window:?}");
        assert_eq!(find_exact(&out.shapes, "模组下载").len(), 1, "大窗口标题「模组下载」");
        assert_eq!(find_exact(&out.shapes, "正在下载模组 · 1 / 2").len(), 1, "状态行「正在下载模组 · 1 / 2」");
        assert_eq!(find_exact(&out.shapes, "取消").len(), 1, "底栏右侧应有「取消」按钮");
        assert_eq!(find_exact(&out.shapes, "速度").len(), 1, "下载中应有速度胶囊");
        assert_eq!(find_exact(&out.shapes, "0 B/s").len(), 1, "还没有字节时速度显示 0 B/s");
        assert!(find_exact(&out.shapes, "1 / 2").is_empty(), "展开后不再画徽标那行进度数字");
        assert_eq!(find_text(&out.shapes, "sodium-0.6.13").len(), 1, "第一行显示带中文前缀的文件名");
        assert_eq!(find_text(&out.shapes, "lithium-0.15").len(), 1, "第二行也列出来（等待）");
        let cards = row_cards(&out.shapes, WINDOW_W - 2.0 * WINDOW_PAD);
        assert_eq!(cards.len(), 2, "两个文件两行：{cards:?}");
        assert_eq!(cards[0].fill, theme::accent_soft(), "正在下载的第一行用浅薄荷活动底");
        assert_eq!(cards[1].fill, theme::CARD_HOVER, "还没轮到的第二行用等待底");
        let tracks = bars(&out.shapes, theme::TRACK);
        assert_eq!(tracks.len(), 2);
        assert!(bars(&out.shapes, theme::accent_fill()).is_empty(), "还没有字节：进度条为空");
        for row in &cards {
            assert!(window.contains_rect(row.rect), "行卡片 {:?} 不得越出大窗口", row.rect);
        }

        // 右上箭头 → 再次最小化回徽标；下载状态（行、活动行、已下载字节）不丢
        {
            let view = ctrl.view_mut().unwrap();
            view.apply_update_file(0, "", Some(1000));
            view.apply_update_bytes(500, 10.5);
        }
        let min_btn = minimize_button_rect(window);
        {
            let view = ctrl.view_mut().unwrap();
            let _ = h.click(view, false, min_btn.center());
            assert!(view.minimized, "点右上最小化键应收回到左下角徽标");
        }
        let out = {
            let view = ctrl.view_mut().unwrap();
            h.warm(view, false)
        };
        assert!(find_card(&out.shapes, WINDOW_W, WINDOW_H).is_none(), "收回到徽标后大窗口不再绘制");
        assert_eq!(find_exact(&out.shapes, "模组下载").len(), 1);
        assert_eq!(find_exact(&out.shapes, "1 / 2").len(), 1);
        {
            let view = ctrl.view.as_ref().unwrap();
            assert_eq!(view.generation(), generation);
            assert_eq!(view.rows.len(), 2);
            assert_eq!(view.active, 0);
            assert!((view.rows[0].fraction - 0.5).abs() < 1e-4, "收起不丢已下载字节：500/1000");
            assert_eq!(view.status_text(), "正在下载模组 · 1 / 2");
        }
    }

    #[test]
    fn download_badge_expands_through_the_restoring_morph_and_minimizes_again() {
        let mut h = Harness::new();
        let mut ctrl = TaskController::default();
        let (_generation, _token) = ctrl.begin_download(vec![
            TaskFile {
                filename: "[钠]sodium-0.6.13.jar".into(),
                total_bytes: Some(1000),
            },
            TaskFile {
                filename: "[锂]lithium-0.15.jar".into(),
                total_bytes: Some(2000),
            },
        ]);
        let content = h.screen;
        let window = window_rect(content);
        let badge = badge_rect(content, h.nav_width);
        let view = ctrl.view_mut().unwrap();
        let _ = h.warm(view, true);
        h.now = 10.2; // 徽标淡入（APPEAR_SECS = 0.14s）已结束
        let out = h.frame(view, true, vec![]).1;
        assert!(view.minimized && !view.is_morphing(), "开始就停在徽标形态，不播缩小过渡");
        assert!(find_card(&out.shapes, WINDOW_W, WINDOW_H).is_none(), "开始不闪大窗口");
        assert_eq!(find_exact(&out.shapes, "模组下载").len(), 1);
        assert_eq!(find_exact(&out.shapes, "1 / 2").len(), 1);

        // 点徽标 → 进入放大过渡（Restoring）：minimized 立刻为 false，从徽标矩形出发
        let t0 = h.now;
        let _ = h.frame(view, true, vec![]);
        let _ = h.frame(view, true, vec![]);
        let _ = h.frame(view, true, vec![egui::Event::PointerMoved(badge.center())]);
        let _ = h.frame(view, true, vec![press(badge.center(), true)]);
        let (action, out) = h.frame(view, true, vec![press(badge.center(), false)]);
        assert!(action.is_none());
        assert!(view.is_morphing(), "点徽标应进入放大过渡（不是瞬切）");
        assert!(!view.minimized, "放大一开始 minimized 就置回 false");
        let morph = view.morph.expect("应有过渡状态");
        assert_eq!(morph.dir, MorphDir::Restoring);
        assert_eq!(morph.started, t0, "放大从点击那一刻开始计时");
        assert_eq!(morph.from, badge, "放大从徽标矩形出发");
        let click_card = morph_card(&out.shapes).expect("点击帧仍画徽标");
        assert!((click_card.rect.min - badge.min).length() < 0.01);

        let d = MORPH_SECS as f64;
        // 0.25D：卡片从徽标向大窗口展开；徽标内容淡出；大窗口内容还没出现
        h.now = t0 + d * 0.25;
        let out = h.frame(view, true, vec![]).1;
        let c25 = morph_card(&out.shapes).expect("0.25D 应画飞行卡片");
        assert!(c25.rect.width() > badge.width() && c25.rect.width() < window.width());
        assert!(c25.rect.height() > badge.height() && c25.rect.height() < window.height());
        assert_eq!(c25.fill, WINDOW_FILL);
        assert_eq!(c25.fill.a(), 255);
        assert!(text_alpha(&out.shapes, "模组下载").is_some_and(|a| a > 0 && a < 255), "徽标标题随卡片展开淡出");
        assert!(find_text(&out.shapes, "正在下载模组").is_empty(), "0.25D 大窗口内容还没开始淡入");

        // 0.75D：大窗口内容淡入（标题、状态行、取消键），实时进度照常
        view.apply_update_file(0, "", Some(1000));
        view.apply_update_bytes(500, 10.5);
        h.now = t0 + d * 0.75;
        let out = h.frame(view, true, vec![]).1;
        let c75 = morph_card(&out.shapes).expect("0.75D 应画飞行卡片");
        assert!(c75.rect.width() < window.width() && c75.rect.width() > badge.width());
        let status_alpha = text_alpha(&out.shapes, "正在下载模组 · 1 / 2").expect("0.75D 状态行已开始淡入");
        assert!(status_alpha > 0 && status_alpha < 255, "大窗口状态行还在淡入：alpha={status_alpha}");
        assert!(text_alpha(&out.shapes, "取消").is_some(), "底栏取消键跟着淡入");
        assert!(find_exact(&out.shapes, "1 / 2").is_empty(), "0.75D 徽标文字已淡尽");

        // D：落到静态大窗口（同一帧就出图形），下载状态与进度不丢
        h.now = t0 + d + 0.001;
        let (action, out) = h.frame(view, true, vec![]);
        assert!(action.is_none());
        assert!(!view.is_morphing() && !view.minimized, "放大走完停在静态大窗口");
        let settled = find_card(&out.shapes, WINDOW_W, WINDOW_H).expect("到 D 的同一帧就应画出静态大窗口");
        assert!((settled.min - window.min).length() < 0.01, "静态大窗口应精确落在 window_rect");
        assert_eq!(find_exact(&out.shapes, "正在下载模组 · 1 / 2").len(), 1);
        assert_eq!(find_exact(&out.shapes, "取消").len(), 1);
        assert_eq!(find_exact(&out.shapes, "模组下载").len(), 1);
        assert!(view.rows[0].fraction > 0.49 && view.rows[0].fraction < 0.51, "过渡期间到达的字节已反映到行进度");

        // 再点右上箭头 → 缩回徽标（Minimizing 过渡），走完停在静态徽标，进度仍在
        let min_btn = minimize_button_rect(window);
        let t1 = h.now;
        let _ = h.frame(view, true, vec![]);
        let _ = h.frame(view, true, vec![]);
        let _ = h.frame(view, true, vec![egui::Event::PointerMoved(min_btn.center())]);
        let _ = h.frame(view, true, vec![press(min_btn.center(), true)]);
        let (action, _out) = h.frame(view, true, vec![press(min_btn.center(), false)]);
        assert!(action.is_none());
        assert!(view.is_morphing(), "点箭头进入缩小过渡");
        assert_eq!(view.morph.unwrap().dir, MorphDir::Minimizing);
        assert_eq!(view.morph.unwrap().started, t1);
        h.now = t1 + d * 0.5;
        let out = h.frame(view, true, vec![]).1;
        let c50 = morph_card(&out.shapes).expect("0.5D 应画飞行卡片");
        assert!(c50.rect.width() < window.width() && c50.rect.width() > badge.width());
        h.now = t1 + d + 0.001;
        let (action, out) = h.frame(view, true, vec![]);
        assert!(action.is_none());
        assert!(!view.is_morphing() && view.minimized, "缩小走完停在徽标形态");
        let settled_badge = morph_card(&out.shapes).expect("到 D 的同一帧就应画出静态徽标");
        assert!((settled_badge.rect.min - badge.min).length() < 0.01);
        assert_eq!(find_exact(&out.shapes, "模组下载").len(), 1);
        assert_eq!(find_exact(&out.shapes, "1 / 2").len(), 1, "缩回徽标后进度文字保留");
        assert!(find_exact(&out.shapes, "取消").is_empty(), "缩回徽标后不再画大窗口");
        assert_eq!(view.status_text(), "正在下载模组 · 1 / 2", "收起 / 展开不丢下载状态");
        assert!((view.rows[0].fraction - 0.5).abs() < 1e-4);
    }

    #[test]
    fn download_stage_tracks_real_bytes_speed_and_failures_then_holds_before_closing() {
        let mut h = Harness::new();
        let mut ctrl = TaskController::default();
        let files = vec![
            TaskFile {
                filename: "[钠]sodium-0.6.13.jar".into(),
                total_bytes: Some(1000),
            },
            TaskFile {
                filename: "[锂]lithium-0.15.jar".into(),
                total_bytes: Some(2000),
            },
        ];
        let (generation, _token) = ctrl.begin_download(files);
        assert_eq!(ctrl.view.as_ref().unwrap().speed_text(10.0), "0 B/s");

        // 第一份文件：0 → 250 → 500 字节（总大小 1000）
        assert!(ctrl.on_update_file(generation, 0, "[钠]sodium-0.6.13.jar", Some(1000)));
        assert!(ctrl.on_update_bytes(generation, 0, 10.0));
        assert!(ctrl.on_update_bytes(generation, 250, 10.2));
        // 首窗 0.3s（到 10.5s）未到：10.25s 还没有读数，仍是 0 B/s
        assert_eq!(ctrl.view.as_ref().unwrap().speed_text(10.25), "0 B/s", "首窗未到不发布读数");
        assert!(ctrl.on_update_bytes(generation, 500, 10.5));
        {
            let view = ctrl.view.as_ref().unwrap();
            assert!((view.rows[0].fraction - 0.5).abs() < 1e-4, "500/1000 应画一半");
            // 首窗：500 字节 / (10.5 − 10.2)s = 1666.67 B/s → 1.6 KB/s（首个读数直接用窗口平均）
            assert!((view.speed.speed_at(10.5) - 500.0 / 0.3).abs() < 1e-3, "速度应为 1666.67 B/s：{}", view.speed.speed_at(10.5));
            assert_eq!(view.speed_text(10.5), "1.6 KB/s");
            assert_eq!(view.speed_text(11.5), "0 B/s", "停住超过 0.9s 没有新字节 → 0 B/s");
            assert_eq!(view.status_text(), "正在下载模组 · 1 / 2");
        }

        // 展开大窗口渲染：第一行进度条一半，底栏速度胶囊实时显示；第二行等待
        ctrl.view_mut().unwrap().minimized = false;
        h.now = 10.6;
        let out = {
            let view = ctrl.view_mut().unwrap();
            h.warm(view, false)
        };
        let tracks = bars(&out.shapes, theme::TRACK);
        let fills = bars(&out.shapes, theme::accent_fill());
        assert_eq!(tracks.len(), 2);
        assert_eq!(fills.len(), 1, "只有第一行有进度");
        assert!((fills[0].width() / tracks[0].width() - 0.5).abs() < 0.01, "行进度条按真实字节 500/1000 画一半");
        assert_eq!(find_exact(&out.shapes, "1.6 KB/s").len(), 1, "底栏应显示实时速度");
        assert_eq!(find_exact(&out.shapes, "速度").len(), 1, "模组下载与更新下载一样带速度胶囊");
        assert_eq!(find_exact(&out.shapes, "正在下载模组 · 1 / 2").len(), 1);
        assert_eq!(find_exact(&out.shapes, "模组下载").len(), 1, "标题「模组下载」");
        assert!(find_exact(&out.shapes, "模组更新").is_empty() && find_exact(&out.shapes, "模组更新检查").is_empty());
        let cards = row_cards(&out.shapes, WINDOW_W - 2.0 * WINDOW_PAD);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].fill, theme::accent_soft(), "正在下载的第一行是活动行");
        assert_eq!(cards[1].fill, theme::CARD_HOVER, "还没开始的行用浅灰蓝底");
        assert_eq!(find_exact(&out.shapes, "50%").len(), 1);
        assert_eq!(find_exact(&out.shapes, "等待").len(), 1);

        // 第一份成功：成功行立即移出下载列表（索引与总计数不变），活动行推进到第二行
        assert!(ctrl.on_update_done(generation, 0, true));
        assert!(ctrl.on_update_file(generation, 1, "[锂]lithium-0.15.jar", Some(2000)));
        assert!(ctrl.on_update_bytes(generation, 1000, 11.0));
        {
            let view = ctrl.view.as_ref().unwrap();
            assert_eq!(view.status_text(), "正在下载模组 · 2 / 2");
            assert!(view.rows[0].done && view.rows[0].dismissed, "成功下载完的模组立即移出列表");
            assert!(!view.rows[1].dismissed);
            assert_eq!(view.active, 1, "活动行推进到下一份");
            assert_eq!(view.progress_k(), 2, "状态行序号按原始索引算");
            assert_eq!(view.badge_progress_text(), "2 / 2");
            assert!(
                (view.overall_fraction() - 0.75).abs() < 1e-4,
                "总进度含已移出的成功行：(1 + 0.5) / 2，实际 {}",
                view.overall_fraction()
            );
            assert!((view.rows[1].fraction - 0.5).abs() < 1e-4, "1000/2000 应画一半");
            // 换文件不重置刷新节奏：上一次发布在 10.5s，下一次刷新点是 11.3s；
            // 11.0s 还没到刷新点，显示值仍是上一次发布的 1.6 KB/s（新文件的 1000 字节已计入窗口待发布）。
            let bps = view.speed.speed_at(11.0);
            assert!((bps - 500.0 / 0.3).abs() < 1e-3, "换文件后、刷新点之前应延续上一次发布的速度：{bps}");
            assert_eq!(view.speed_text(11.0), "1.6 KB/s");
        }
        h.now = 11.05;
        let out = {
            let view = ctrl.view_mut().unwrap();
            h.frame(view, false, vec![]).1
        };
        assert_eq!(find_exact(&out.shapes, "1.6 KB/s").len(), 1, "刷新点之前底栏仍显示上一次发布的速度");
        assert!(find_text(&out.shapes, "sodium-0.6.13").is_empty(), "已成功下载的模组应移出列表");
        let cards = row_cards(&out.shapes, WINDOW_W - 2.0 * WINDOW_PAD);
        assert_eq!(cards.len(), 1, "成功行移出后列表只剩第二行");
        assert_eq!(cards[0].fill, theme::accent_soft(), "剩下的第二行是活动行");
        let tracks = bars(&out.shapes, theme::TRACK);
        let fills = bars(&out.shapes, theme::accent_fill());
        assert_eq!((tracks.len(), fills.len()), (1, 1));
        assert!((fills[0].width() / tracks[0].width() - 0.5).abs() < 0.01);
        assert_eq!(find_exact(&out.shapes, "50%").len(), 1);
        assert_eq!(find_exact(&out.shapes, "正在下载模组 · 2 / 2").len(), 1);

        // 第二份失败：失败行留在列表里标红，不被移出
        assert!(ctrl.on_update_done(generation, 1, false));
        {
            let view = ctrl.view.as_ref().unwrap();
            assert!(view.rows[1].failed && view.rows[1].done);
            assert!(!view.rows[1].dismissed, "失败行不能悄悄移出列表");
            assert!(view.rows[0].dismissed);
            assert!((view.rows[1].fraction - 0.5).abs() < 1e-4, "失败行保留已下载比例");
            assert_eq!(view.status_text(), "正在下载模组 · 2 / 2");
        }
        // 全部结束：收下结果 → 完成停留
        assert!(ctrl.accept_downloaded(generation), "当前这一轮的完成消息应被接受");
        {
            let view = ctrl.view.as_ref().unwrap();
            assert!(view.is_finishing(), "结果到达后进入完成停留");
            assert_eq!(view.status_text(), "下载完成 · 2 / 2");
            assert_eq!(view.badge_text(), "模组下载 · 2 / 2");
            assert_eq!(view.progress_k(), 2);
            assert!(view.rows[0].done && view.rows[1].done);
            assert!(view.rows[0].dismissed, "完成停留时成功行仍不在下载列表里");
            assert!(!view.rows[1].dismissed, "完成停留时失败行仍留在下载列表里");
            assert!((view.overall_fraction() - 0.75).abs() < 1e-4);
        }
        h.now = 12.0;
        let (action, out) = {
            let view = ctrl.view_mut().unwrap();
            let (action, out) = h.frame(view, false, vec![]);
            (action, out)
        };
        assert!(action.is_none(), "完成停留首帧不关闭");
        assert_eq!(find_exact(&out.shapes, "下载完成 · 2 / 2").len(), 1);
        assert_eq!(find_exact(&out.shapes, "模组下载").len(), 1);
        assert_eq!(bars(&out.shapes, theme::DANGER).len(), 1, "失败行应画成警示色进度条");
        let cards = row_cards(&out.shapes, WINDOW_W - 2.0 * WINDOW_PAD);
        assert_eq!(cards.len(), 1, "成功行已移出，完成停留时只剩失败行");
        assert_eq!(cards[0].fill, theme::DANGER_TINT);
        assert_eq!(find_exact(&out.shapes, "失败").len(), 1);
        assert!(find_exact(&out.shapes, "速度").is_empty(), "完成停留时隐藏速度胶囊");
        assert!(find_exact(&out.shapes, "0 B/s").is_empty());
        assert_eq!(find_exact(&out.shapes, "关闭").len(), 1, "完成停留时按钮变成「关闭」");
        assert!(find_exact(&out.shapes, "取消").is_empty());

        // 停留 0.75s 后自动关闭
        h.now = 12.0 + COMPLETION_HOLD_SECS as f64 - 0.05;
        let (action, _out) = {
            let view = ctrl.view_mut().unwrap();
            h.frame(view, false, vec![])
        };
        assert!(action.is_none(), "停留未到期不关闭");
        h.now = 12.0 + COMPLETION_HOLD_SECS as f64 + 0.01;
        let (action, out) = {
            let view = ctrl.view_mut().unwrap();
            h.frame(view, false, vec![])
        };
        assert_eq!(action, Some(TaskAction::Close), "停留到期应自动关闭");
        assert!(find_card(&out.shapes, WINDOW_W, WINDOW_H).is_none(), "到期这一帧不再画大窗口");
        ctrl.close();
        assert!(ctrl.view.is_none() && !ctrl.is_active(), "关闭后任务视图收起");
        assert!(!ctrl.accept_downloaded(generation), "关闭后迟到的完成不收");

        // 最小化（默认徽标）状态下完成：徽标直接消失，不进入大窗口的完成停留
        let mut mini = TaskController::default();
        let (g2, _t2) = mini.begin_download(vec![
            TaskFile {
                filename: "[铜]copper.jar".into(),
                total_bytes: Some(300),
            },
            TaskFile {
                filename: "[铁]iron.jar".into(),
                total_bytes: Some(300),
            },
        ]);
        assert!(mini.on_update_file(g2, 0, "", Some(300)));
        assert!(mini.on_update_bytes(g2, 300, 10.2));
        assert!(mini.on_update_done(g2, 0, true));
        {
            let view = mini.view.as_ref().unwrap();
            assert!(view.minimized && !view.is_finishing());
            assert_eq!(view.badge_text(), "模组下载 · 2 / 2", "第一份完成后徽标进度推进到 2 / 2");
            assert_eq!(view.status_text(), "正在下载模组 · 2 / 2");
        }
        assert!(mini.on_update_file(g2, 1, "", Some(300)));
        assert!(mini.on_update_bytes(g2, 150, 10.5));
        assert!(mini.on_update_done(g2, 1, true));
        assert!(mini.accept_downloaded(g2));
        assert!(mini.view.is_none() && !mini.is_active(), "最小化时下载完成应直接收起徽标，不进入完成停留");
        assert!(!mini.accept_downloaded(g2), "收下过一次的完成消息不再重复接受");
    }

    #[test]
    fn appending_downloads_adds_rows_without_disturbing_the_running_task() {
        let mut h = Harness::new();
        let mut ctrl = TaskController::default();
        let (generation, token) = ctrl.begin_download(vec![TaskFile {
            filename: "[钠]sodium-0.6.13.jar".into(),
            total_bytes: Some(1000),
        }]);
        assert!(ctrl.on_update_file(generation, 0, "", Some(1000)));
        assert!(ctrl.on_update_bytes(generation, 250, 10.25));

        // 运行中追加两份：并进同一任务、同一代号、同一令牌；默认仍缩在左下角
        let first = ctrl.append_download(vec![
            TaskFile {
                filename: "[锂]lithium-0.15.jar".into(),
                total_bytes: Some(2000),
            },
            TaskFile {
                filename: "[磷]phosphor-1.0.jar".into(),
                total_bytes: None,
            },
        ]);
        assert_eq!(first, Some(1), "新行从第 2 行（序号 1）开始");
        {
            let view = ctrl.view.as_ref().unwrap();
            assert_eq!(view.generation(), generation);
            assert_eq!(view.rows.len(), 3);
            assert!(view.minimized, "追加不弹出大窗口，仍保持最小化");
            assert_eq!(view.active, 0, "追加不打断正在下载的活动行");
            assert_eq!(view.status_text(), "正在下载模组 · 1 / 3");
            assert_eq!(view.badge_text(), "模组下载 · 1 / 3");
            assert!(view.rows[1].fraction == 0.0 && !view.rows[1].done && !view.rows[1].dismissed);
            assert_eq!(view.rows[1].filename, "[锂]lithium-0.15.jar");
            assert_eq!(view.rows[1].total_bytes, Some(2000));
            assert_eq!(view.rows[2].total_bytes, None);
            assert!((view.rows[0].fraction - 0.25).abs() < 1e-4, "第一行已有的下载进度不受影响");
            assert!((view.overall_fraction() - 0.25 / 3.0).abs() < 1e-4, "总进度按新的总数 N = 3 均摊");
        }
        assert!(!token.is_cancelled(), "追加沿用同一轮的取消令牌");
        // 徽标渲染：进度变成 1 / 3，仍只画徽标
        let out = {
            let view = ctrl.view_mut().unwrap();
            h.warm(view, false)
        };
        assert_eq!(find_exact(&out.shapes, "1 / 3").len(), 1);
        assert!(find_card(&out.shapes, WINDOW_W, WINDOW_H).is_none(), "追加后仍只画左下角徽标");

        // 展开状态下追加：保持展开，不重置自动跟随
        {
            let view = ctrl.view_mut().unwrap();
            let _ = h.click(view, false, badge_rect(h.screen, h.nav_width).center());
            assert!(!view.minimized, "点徽标展开");
        }
        assert_eq!(
            ctrl.append_download(vec![TaskFile {
                filename: "[铜]copper-2.0.jar".into(),
                total_bytes: Some(10),
            }]),
            Some(3)
        );
        {
            let view = ctrl.view.as_ref().unwrap();
            assert!(!view.minimized, "展开态追加不把窗口收回去");
            assert_eq!(view.rows.len(), 4);
            assert_eq!(view.status_text(), "正在下载模组 · 1 / 4");
            assert!(view.follow_active);
            assert_eq!(view.active, 0);
        }

        // 逐个完成：成功行移出、活动行推进，追加的行按原始索引收事件
        assert!(ctrl.on_update_done(generation, 0, true));
        assert!(ctrl.on_update_file(generation, 1, "", Some(2000)));
        assert!(ctrl.on_update_bytes(generation, 1000, 10.5));
        {
            let view = ctrl.view.as_ref().unwrap();
            assert!(view.rows[0].dismissed);
            assert_eq!(view.active, 1);
            assert_eq!(view.status_text(), "正在下载模组 · 2 / 4");
            assert_eq!(view.badge_progress_text(), "2 / 4");
            assert!((view.overall_fraction() - 0.375).abs() < 1e-4, "(1 + 0.5 + 0 + 0) / 4 = 0.375");
        }
        assert!(ctrl.on_update_done(generation, 1, true));
        assert!(ctrl.on_update_file(generation, 2, "", None));
        assert!(ctrl.on_update_bytes(generation, 0, 10.6));
        assert!(ctrl.on_update_done(generation, 2, true));
        assert!(ctrl.on_update_file(generation, 3, "", Some(10)));
        {
            let view = ctrl.view.as_ref().unwrap();
            assert_eq!(view.active, 3, "追加的第四行轮到成为活动行");
            assert_eq!(view.status_text(), "正在下载模组 · 4 / 4");
            assert!(view.rows[0].dismissed && view.rows[1].dismissed && view.rows[2].dismissed);
            assert!(!view.rows[3].dismissed && !view.rows[3].done);
        }
        assert!(ctrl.on_update_done(generation, 3, true));
        assert!(ctrl.accept_downloaded(generation));
        assert!(ctrl.view.as_ref().unwrap().is_finishing());
        // 完成停留期间不再收追加，也不破坏当前列表
        assert_eq!(
            ctrl.append_download(vec![TaskFile {
                filename: "[金]gold.jar".into(),
                total_bytes: None,
            }]),
            None,
            "完成停留期间不收追加"
        );
        {
            let view = ctrl.view.as_ref().unwrap();
            assert!(view.is_finishing());
            assert_eq!(view.rows.len(), 4, "被拒的追加不改变任务列表");
            assert_eq!(view.status_text(), "下载完成 · 4 / 4");
        }

        // 检查 / 更新任务活跃时不收下载追加，也不改动它们的视图
        let mut check = TaskController::default();
        let (cg, _ct) = check.begin_check(vec!["a.jar".into()]);
        assert_eq!(check.kind(), Some(TaskKind::Check));
        assert_eq!(
            check.append_download(vec![TaskFile {
                filename: "x.jar".into(),
                total_bytes: None,
            }]),
            None,
            "检查任务活跃时不收下载追加"
        );
        assert_eq!(check.view.as_ref().unwrap().rows.len(), 1);
        assert!(!check.view.as_ref().unwrap().minimized);
        assert!(!check.on_update_file(cg, 0, "x.jar", Some(1)), "下载的逐文件事件不能串进检查视图");
        assert!(!check.on_update_bytes(cg, 5, 1.0));
        assert!(!check.on_update_done(cg, 0, true));
        assert_eq!(check.view.as_ref().unwrap().rows[0].filename, "a.jar");
        assert_eq!(check.view.as_ref().unwrap().rows[0].fraction, 0.0);

        let mut upd = TaskController::default();
        let (ug, _ut) = upd.begin_update(vec![TaskFile {
            filename: "u.jar".into(),
            total_bytes: Some(100),
        }]);
        assert_eq!(upd.kind(), Some(TaskKind::Update));
        assert_eq!(
            upd.append_download(vec![TaskFile {
                filename: "x.jar".into(),
                total_bytes: None,
            }]),
            None,
            "更新任务活跃时不收下载追加"
        );
        assert_eq!(upd.view.as_ref().unwrap().rows.len(), 1);
        assert!(!upd.view.as_ref().unwrap().minimized);
        assert_eq!(upd.view.as_ref().unwrap().title(), "模组更新");
        // 下载控制器也不收检查事件
        let mut dl = TaskController::default();
        let (dg, _dt) = dl.begin_download(vec![TaskFile {
            filename: "[钠]sodium.jar".into(),
            total_bytes: Some(1000),
        }]);
        dl.on_scan_progress(dg, &check_event(0, 1.0, true));
        assert_eq!(dl.view.as_ref().unwrap().rows[0].fraction, 0.0, "检查进度事件不能推进下载行");
        assert!(!dl.view.as_ref().unwrap().rows[0].done);
        // 更新控制器不接受下载的完成消息；下载控制器不接受更新的完成消息
        assert!(upd.accept_updated(ug));
        assert!(!upd.accept_downloaded(ug), "Update 任务的完成不走 accept_downloaded");
        assert!(!dl.accept_updated(dg), "Download 任务的完成不走 accept_updated");
        assert!(!dl.view.as_ref().unwrap().is_finishing(), "被拒的完成消息不改变下载任务");
    }

    #[test]
    fn cancelling_a_download_stops_late_events_and_a_new_round_starts_clean() {
        let mut h = Harness::new();
        let mut ctrl = TaskController::default();
        let (generation, token) = ctrl.begin_download(vec![
            TaskFile {
                filename: "[钠]sodium-0.6.13.jar".into(),
                total_bytes: Some(1000),
            },
            TaskFile {
                filename: "[锂]lithium-0.15.jar".into(),
                total_bytes: Some(2000),
            },
        ]);
        assert!(ctrl.on_update_file(generation, 0, "", Some(1000)));
        assert!(ctrl.on_update_bytes(generation, 400, 10.4));

        // 展开大窗口，点底栏「取消」
        ctrl.view_mut().unwrap().minimized = false;
        let out = {
            let view = ctrl.view_mut().unwrap();
            h.warm(view, false)
        };
        assert_eq!(find_exact(&out.shapes, "正在下载模组 · 1 / 2").len(), 1);
        let cancel_pos = cancel_button_rect(window_rect(h.screen)).center();
        let action = {
            let view = ctrl.view_mut().unwrap();
            h.click(view, false, cancel_pos)
        };
        assert_eq!(action, Some(TaskAction::Cancel), "点底栏「取消」应返回 Cancel 动作");
        assert!(!token.is_cancelled(), "点按钮只交回动作，由调用方决定取消");

        // 调用方执行取消：令牌置位、视图收起、代号推进
        assert_eq!(ctrl.cancel(), CancelOutcome::Cancelled(TaskKind::Download));
        assert!(token.is_cancelled(), "取消应置位共享令牌，worker 据此停下");
        assert!(!ctrl.is_active() && ctrl.view.is_none(), "取消后大窗口 / 徽标立即消失");
        assert_eq!(ctrl.cancel(), CancelOutcome::None, "重复取消安全");
        // 迟到消息一律不认
        assert!(!ctrl.on_update_bytes(generation, 600, 10.6));
        assert!(!ctrl.on_update_done(generation, 0, true));
        assert!(!ctrl.accept_downloaded(generation), "取消后迟到的完成不收");
        assert!(!ctrl.is_active());

        // 立刻再下一轮：新代号、新令牌；旧代号的迟到消息不影响新任务
        let (next, next_token) = ctrl.begin_download(vec![TaskFile {
            filename: "[铜]copper-2.0.jar".into(),
            total_bytes: Some(500),
        }]);
        assert_ne!(next, generation, "新一轮代号必须不同");
        assert!(!next_token.is_cancelled());
        assert!(ctrl.view.as_ref().unwrap().minimized, "新一轮仍默认缩在左下角");
        assert!(!ctrl.on_update_bytes(generation, 400, 10.7), "上一轮的迟到字节被丢弃");
        assert!(!ctrl.on_update_done(generation, 0, true), "上一轮的迟到结束被丢弃");
        {
            let view = ctrl.view.as_ref().unwrap();
            assert_eq!(view.rows.len(), 1);
            assert_eq!(view.rows[0].fraction, 0.0);
            assert_eq!(view.rows[0].filename, "[铜]copper-2.0.jar");
            assert!(!view.rows[0].done);
        }
        assert!(ctrl.on_update_file(next, 0, "", Some(500)));
        assert!(ctrl.on_update_bytes(next, 250, 10.9));
        assert!((ctrl.view.as_ref().unwrap().rows[0].fraction - 0.5).abs() < 1e-4);
        assert!(ctrl.on_update_done(next, 0, true));
        assert!(ctrl.accept_downloaded(next));
        assert!(ctrl.view.is_none() && !ctrl.is_active(), "第二轮最小化完成：徽标直接消失");
        assert!(token.is_cancelled() && !next_token.is_cancelled(), "旧令牌保持取消态，新令牌不受影响");

        // 最小化在徽标形态时取消：同样立即收起，令牌置位
        let mut mini = TaskController::default();
        let (mg, mt) = mini.begin_download(vec![TaskFile {
            filename: "a.jar".into(),
            total_bytes: None,
        }]);
        assert!(mini.view.as_ref().unwrap().minimized);
        assert_eq!(mini.cancel(), CancelOutcome::Cancelled(TaskKind::Download));
        assert!(mt.is_cancelled() && mini.view.is_none() && !mini.is_active());
        assert!(!mini.on_update_bytes(mg, 1, 1.0));
    }
}
