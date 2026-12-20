//! 顶栏那道「透明 / 实心」之间的擦除。
//!
//! 勾上「顶部标题栏透明」本来是一瞬间的事：顶栏底色、上面那行字、右边那排按钮
//! 会在同一帧里全换成另一副样子。这里把它做成一条斜着扫过去的擦除 ——
//! 打开透明时，透明从右下往左上长；关掉时，实心色从左上往右下长。
//!
//! 做法和换主题色的水花（`ripple.rs`）同源：趁顶栏还是旧样子先抓一张整屏，
//! 之后每帧把**旧顶栏那一块**贴回还没被擦到的部分。这样字和按钮的颜色都是对的 ——
//! 旧的一侧用的就是旧墨色，新的一侧已经是新墨色，中间不会出现「深底配深字」那半秒。
//!
//! 两处和第一版不同：
//! - **分界线斜过来**：等值线不再是竖线，而是 45°。场取 `(x - left) + (y - top)`，
//!   它的等值线在像素坐标里正好是 45°。
//! - **分界线是软的**：不再是一个硬边的矩形，而是一张顶点带透明度的网格，
//!   透明度沿那条斜线做 smoothstep 过渡。中间有一段几十像素的羽化带，
//!   看上去像擦过去的一道雾，而不是一刀切。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::epaint::Vertex;
use egui::{Color32, Mesh, Pos2, Rect, TextureId};

use crate::theme;

/// 擦一趟要多久。比换主题色快一点：顶栏窄，走完不需要那么久。
pub const DURATION: Duration = Duration::from_millis(420);

/// 截图迟迟不回来就别等了：顶栏已经是新样子，直接当擦完。
const CAPTURE_TIMEOUT: Duration = Duration::from_millis(250);

/// 顶栏高度，和 `Panel::top("titlebar").exact_size(...)` 对齐。
pub const BAR_HEIGHT: f32 = 38.0;

/// 分界线有多软：这个宽度（像素，沿斜线的法向）内从全旧渐变到全新。
///
/// 太窄就是硬边（第一版的样子），太宽则整条顶栏都在半透明里，字会发虚。
/// 34 在这个高度上大概是「看得出是擦过去的一道，但找不到那条线」。
const FEATHER_PX: f32 = 34.0;

/// 网格横向的格子宽度（像素）。羽化带 34px 宽，8px 一格能把它分到四格以上。
const CELL: f32 = 8.0;

/// 网格横向最多切多少格。窗口拉到 4K 也不至于一帧铺出上万三角形。
const MAX_COLS: usize = 160;

/// 网格纵向切几行。顶栏只有 38px 高，八行足够让斜边看不出折线。
const ROWS: usize = 8;

/// 往哪个方向擦。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dir {
    /// 打开透明：透明从右下往左上长，旧画面留在左上那一侧。
    RevealFromRight,
    /// 关掉透明：实心色从左上往右下长，旧画面留在右下那一侧。
    FillFromLeft,
}

/// 一次擦除的全部状态。
pub struct Wipe {
    dir: Option<Dir>,
    /// 要灌进主题的那个值；截图到手之前一直压着不生效。
    to: Option<bool>,
    /// 旧顶栏所在的整屏画面。每擦一次换一个新的 Arc，上一轮在路上的回调自然落空。
    shot: Arc<Mutex<Option<egui::ColorImage>>>,
    tex: Option<egui::TextureHandle>,
    asked_at: Option<Instant>,
    /// 什么时候开始擦的。截图回来之前一直是 None，那段时间顶栏已经是新样子了。
    /// 按帧累加，切后台再回来不会一步擦完。
    started_at: Option<theme::Clock>,
}

impl Default for Wipe {
    fn default() -> Self {
        Self {
            dir: None,
            to: None,
            shot: Arc::new(Mutex::new(None)),
            tex: None,
            asked_at: None,
            started_at: None,
        }
    }
}

impl Wipe {
    /// 拨了开关。
    ///
    /// **新样子要等截图到手才灌进主题**。这一帧要趁顶栏还是旧样子把它拍下来；
    /// 提早就 `set_transparent_titlebar` 的话，拍到的就是已经换过的那一条，
    /// 旧图和新图一模一样，擦了个寂寞。
    pub fn begin(&mut self, ctx: &egui::Context, on: bool) {
        self.clear();
        let dir = if on {
            Dir::RevealFromRight
        } else {
            Dir::FillFromLeft
        };
        if !theme::animations_on() {
            theme::set_transparent_titlebar(on);
            return;
        }
        self.dir = Some(dir);
        self.to = Some(on);
        self.asked_at = Some(Instant::now());
        let slot = Arc::clone(&self.shot);
        let wake = ctx.clone();
        ctx.request_screenshot(move |image| {
            if let Ok(mut slot) = slot.lock() {
                *slot = Some((*image).clone());
            }
            // 回调不自己催帧，不叫这一下这张图要等到下次有人动鼠标才被收走。
            wake.request_repaint();
        });
    }

    /// 每帧叫一次。返回 true 表示还得接着画。
    pub fn poll(&mut self, ctx: &egui::Context) -> bool {
        if self.dir.is_none() {
            return false;
        }
        if self.tex.is_none() {
            let image = self.shot.lock().ok().and_then(|mut slot| slot.take());
            if let Some(image) = image {
                self.tex = Some(ctx.load_texture(
                    "aicraft-titlebar-wipe",
                    image,
                    egui::TextureOptions::LINEAR,
                ));
            } else if self.asked_at.is_some_and(|at| at.elapsed() > CAPTURE_TIMEOUT) {
                // 有些环境就不给截图：不擦了，直接换成新样子。
                self.apply();
                self.clear();
                return false;
            } else {
                return true;
            }
        }
        // 旧画面已经拿到手，现在才把新样子灌进主题 —— 从这一帧起顶栏按新样子画，
        // 旧的那一截由 `paint` 盖回去。
        self.apply();
        // 钟在 `poll` 里推进：它每帧都会被叫一次，`paint` 可能因为别处提前
        // 返回而漏掉一帧，靠它推就会卡住不结束。
        let clock = self.started_at.get_or_insert_with(theme::Clock::new);
        if clock.tick(ctx) < DURATION.as_secs_f32() {
            return true;
        }
        self.clear();
        false
    }

    /// 把攒着的开关值灌进主题。灌过就清掉，免得每帧重复写。
    fn apply(&mut self) {
        if let Some(on) = self.to.take() {
            theme::set_transparent_titlebar(on);
        }
    }

    fn clear(&mut self) {
        self.dir = None;
        self.to = None;
        self.tex = None;
        self.asked_at = None;
        self.started_at = None;
    }

    /// 正在擦吗。
    #[cfg(test)]
    pub fn is_active(&self) -> bool {
        self.dir.is_some()
    }

    /// 把还没擦到的旧顶栏贴回去。
    pub fn paint(&self, ctx: &egui::Context) {
        let (Some(dir), Some(tex), Some(clock)) = (self.dir, &self.tex, self.started_at) else {
            return;
        };
        let t = clock.elapsed() / DURATION.as_secs_f32();
        if t >= 1.0 {
            return;
        }
        let content = ctx.content_rect();
        let mesh = wipe_mesh(bar_rect(content), content, dir, ease(t), tex.id());
        if mesh.vertices.is_empty() {
            return;
        }
        ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::unique("aicraft-titlebar-wipe"),
        ))
        .add(egui::Shape::mesh(mesh));
    }
}

/// 顶栏占的那一块：整幅宽、`BAR_HEIGHT` 高，贴着窗口顶端。
pub fn bar_rect(content: Rect) -> Rect {
    Rect::from_min_size(content.min, egui::vec2(content.width(), BAR_HEIGHT))
}

/// 点在擦除方向上的位置，0 在左上角、1 在右下角。
///
/// `(x - left) + (y - top)` 的等值线在像素坐标里是 45° 斜线 —— 这就是那条斜边。
/// 除以 `宽 + 高` 是把它压到 0..=1，好和进度直接比。
pub fn field(bar: Rect, pos: Pos2) -> f32 {
    let span = bar.width() + bar.height();
    if span <= 0.0 {
        return 0.0;
    }
    ((pos.x - bar.left()) + (pos.y - bar.top())) / span
}

/// 某个进度上，位置 `pos` 还该留多少旧画面（0 = 全新，1 = 全旧）。
///
/// `feather` 是羽化带在同一个 0..=1 尺度上的半宽 —— 分界线两侧各铺这么宽，
/// 所以分界线本身看不见，只看得见「擦过去」这件事。
pub fn edge_alpha(dir: Dir, f: f32, p: f32, feather: f32) -> f32 {
    let p = p.clamp(0.0, 1.0);
    let feather = feather.max(1e-4);
    // 阈值要走完「越过两头各一个羽化带」那么长，否则第一帧和最后一帧会露出
    // 一个已经擦掉的角。
    match dir {
        Dir::RevealFromRight => {
            let threshold = (1.0 + feather) - (1.0 + 2.0 * feather) * p;
            1.0 - smoothstep(threshold - feather, threshold + feather, f)
        }
        Dir::FillFromLeft => {
            let threshold = -feather + (1.0 + 2.0 * feather) * p;
            smoothstep(threshold - feather, threshold + feather, f)
        }
    }
}

/// 白底上带色的那种 `Color32`：透明度够用时比手动拆四个分量省事。
fn veil(alpha: f32) -> Color32 {
    Color32::from_white_alpha((alpha.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    if edge1 <= edge0 {
        return if x < edge0 { 0.0 } else { 1.0 };
    }
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// 一块屏幕上的点在整张截图里对应的 uv。
pub fn uv_at(content: Rect, pos: Pos2) -> Pos2 {
    let width = content.width().max(1.0);
    let height = content.height().max(1.0);
    Pos2::new(
        (pos.x - content.left()) / width,
        (pos.y - content.top()) / height,
    )
}

/// 一张铺满顶栏、顶点透明度按斜向羽化带渐变的网格。
///
/// 顶点色是「白色 × 该点的旧画面留存度」，纹理就是那张截图 —— 两者相乘，
/// 于是这一整条顶栏里，擦过的地方完全透明、没擦到的地方原样、中间是软的。
pub fn wipe_mesh(bar: Rect, content: Rect, dir: Dir, p: f32, texture: TextureId) -> Mesh {
    let mut mesh = Mesh::with_texture(texture);
    if bar.width() <= 0.0 || bar.height() <= 0.0 {
        return mesh;
    }
    let cols = ((bar.width() / CELL).ceil() as usize).clamp(1, MAX_COLS);
    let feather = FEATHER_PX / (bar.width() + bar.height()).max(1.0);
    for row in 0..=ROWS {
        let y = bar.top() + bar.height() * (row as f32 / ROWS as f32);
        for col in 0..=cols {
            let x = bar.left() + bar.width() * (col as f32 / cols as f32);
            let pos = Pos2::new(x, y);
            mesh.vertices.push(Vertex {
                pos,
                uv: uv_at(content, pos),
                color: veil(edge_alpha(dir, field(bar, pos), p, feather)),
            });
        }
    }
    let stride = (cols + 1) as u32;
    for row in 0..ROWS as u32 {
        for col in 0..cols as u32 {
            let i = row * stride + col;
            mesh.indices.extend_from_slice(&[i, i + 1, i + stride]);
            mesh.indices.extend_from_slice(&[i + 1, i + stride + 1, i + stride]);
        }
    }
    mesh
}

/// 进度 → 擦到哪儿了。先快后慢：手一拨就动，到边上收得稳。
pub fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t) * (1.0 - t) * (1.0 - t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen() -> Rect {
        Rect::from_min_size(Pos2::new(0.0, 0.0), egui::vec2(900.0, 620.0))
    }

    fn bar() -> Rect {
        bar_rect(screen())
    }

    fn feather() -> f32 {
        FEATHER_PX / (bar().width() + bar().height())
    }

    /// 找某个高度上「旧画面占比正好一半」那一列，返回它的 x。
    ///
    /// 网格顶点的透明度就是画上去的透明度，所以直接读顶点色即可 ——
    /// 这条用例盯的是「斜」和「软」这两件事在顶点上真的成立。
    fn crossing_x(dir: Dir, p: f32, y: f32) -> Option<f32> {
        let mesh = wipe_mesh(bar(), screen(), dir, p, TextureId::default());
        let cols = mesh.vertices.len() / (ROWS + 1) - 1;
        let stride = cols + 1;
        let row = (((y - bar().top()) / (bar().height() / ROWS as f32)).round() as usize).min(ROWS);
        for col in 0..cols {
            let a = mesh.vertices[row * stride + col].color.a() as f32 / 255.0;
            let b = mesh.vertices[row * stride + col + 1].color.a() as f32 / 255.0;
            // 顶点是 8px 一格，直接取格子左边界会带来一整格的误差 ——
            // 这里按透明度线性插值，把交点算到像素以内，才量得出「斜了多少」。
            if (a - 0.5) * (b - 0.5) <= 0.0 && (a - b).abs() > 1e-6 {
                let x0 = mesh.vertices[row * stride + col].pos.x;
                let x1 = mesh.vertices[row * stride + col + 1].pos.x;
                return Some(x0 + (x1 - x0) * ((a - 0.5) / (a - b)));
            }
        }
        None
    }


    #[test]
    fn the_bar_sits_along_the_top_edge() {
        let bar = bar();
        assert_eq!(bar.height(), BAR_HEIGHT);
        assert_eq!(bar.width(), 900.0);
        assert_eq!(bar.top(), 0.0);
    }

    /// 分界线是斜的，而且斜得差不多 45°：顶上一行和底下一行差出整整一个顶栏高度。
    ///
    /// 竖着切（第一版）时这个差是 0；斜到 45° 时是 `bar.height()`。
    #[test]
    fn the_boundary_is_tilted_about_45_degrees() {
        let bar = bar();
        let top = crossing_x(Dir::RevealFromRight, 0.5, bar.top() + 0.5).expect("顶上该有分界");
        let bottom =
            crossing_x(Dir::RevealFromRight, 0.5, bar.bottom() - 0.5).expect("底下该有分界");
        let shift = (top - bottom).abs();
        assert!(
            (shift - bar.height()).abs() < bar.height() * 0.15,
            "分界线该斜出 {:.1}px（45°），实际 {shift:.1}px",
            bar.height()
        );
    }

    /// 分界线是软的：不存在「上一列全旧、下一列全新」那种一刀切。
    ///
    /// 羽化带里必须有一串半透明顶点，否则看上去还是一条硬边。
    #[test]
    fn the_edge_is_feathered_instead_of_cut() {
        let mesh = wipe_mesh(bar(), screen(), Dir::RevealFromRight, 0.5, TextureId::default());
        let soft = mesh
            .vertices
            .iter()
            .filter(|v| {
                let a = v.color.a();
                a > 8 && a < 247
            })
            .count();
        assert!(
            soft > ROWS * 2,
            "羽化带里该有一片半透明，实际只有 {soft} 个顶点"
        );
    }

    /// 羽化带的宽度大致就是 `FEATHER_PX`：从全旧到全新跨过这么远。
    #[test]
    fn the_feather_band_is_as_wide_as_asked() {
        let fw = feather();
        // 阈值两侧各走一个半羽化带，占比就该从全旧掉到全新。
        let far_old = edge_alpha(Dir::RevealFromRight, 0.5 - fw * 1.5, 0.5, fw);
        let far_new = edge_alpha(Dir::RevealFromRight, 0.5 + fw * 1.5, 0.5, fw);
        assert!(far_old > 0.99, "羽化带之前该是全旧，实际 {far_old}");
        assert!(far_new < 0.01, "羽化带之后该是全新，实际 {far_new}");
        // 正中央正好一半：这就是「看得见擦过去，找不到那条线」。
        let mid = edge_alpha(Dir::RevealFromRight, 0.5, 0.5, fw);
        assert!((mid - 0.5).abs() < 0.02, "分界正中该是一半，实际 {mid}");
    }

    /// 进度两头都要干净：起点整条都是旧的，终点一点不剩。
    #[test]
    fn the_wipe_starts_full_and_ends_empty() {
        for dir in [Dir::RevealFromRight, Dir::FillFromLeft] {
            let start = wipe_mesh(bar(), screen(), dir, 0.0, TextureId::default());
            assert!(
                start.vertices.iter().all(|v| v.color.a() == 255),
                "{dir:?} 起点该整条都是旧画面"
            );
            let end = wipe_mesh(bar(), screen(), dir, 1.0, TextureId::default());
            assert!(
                end.vertices.iter().all(|v| v.color.a() == 0),
                "{dir:?} 终点该一点不剩"
            );
        }
    }

    /// 中间那一帧：一半清一半糊，两个方向的分界在自己该在的一侧。
    #[test]
    fn each_direction_leaves_the_old_bar_on_its_own_side() {
        let bar = bar();
        let y = bar.center().y;
        let left = Pos2::new(bar.left() + 6.0, y);
        let right = Pos2::new(bar.right() - 6.0, y);
        let fw = feather();
        let keeps_left = |pos: Pos2| {
            edge_alpha(Dir::RevealFromRight, field(bar, pos), 0.5, fw)
        };
        let keeps_right = |pos: Pos2| edge_alpha(Dir::FillFromLeft, field(bar, pos), 0.5, fw);
        assert!(keeps_left(left) > 0.9, "打开透明时左边该还是旧的");
        assert!(keeps_left(right) < 0.1, "打开透明时右边该已经透了");
        assert!(keeps_right(right) > 0.9, "关掉透明时右边该还是旧的");
        assert!(keeps_right(left) < 0.1, "关掉透明时左边该已经实心");
    }

    /// 截图里取的是顶栏那一截：横着铺满，竖着只有最上面一条。
    #[test]
    fn the_bar_maps_to_the_top_strip_of_the_screenshot() {
        let content = screen();
        let uv = uv_at(content, Pos2::new(content.right(), bar().bottom()));
        assert_eq!(uv.x, 1.0);
        assert!((uv.y - BAR_HEIGHT / 620.0).abs() < 1e-5);
        let uv = uv_at(content, content.min);
        assert_eq!(uv.x, 0.0);
        assert_eq!(uv.y, 0.0);
    }

    /// 网格本身得是合法的：三角形索引不能越界，顶点数要和格子对上。
    #[test]
    fn the_mesh_is_well_formed() {
        let mesh = wipe_mesh(bar(), screen(), Dir::FillFromLeft, 0.4, TextureId::default());
        let vertices = mesh.vertices.len() as u32;
        assert!(mesh.indices.iter().all(|i| *i < vertices));
        assert_eq!(mesh.indices.len() % 3, 0);
        assert_eq!(vertices as usize % (ROWS + 1), 0);
    }

    /// 宽度为零的顶栏（窗口最小化的中间态）不能把网格算炸。
    #[test]
    fn a_collapsed_bar_draws_nothing() {
        let flat = Rect::from_min_size(Pos2::ZERO, egui::vec2(0.0, 0.0));
        let mesh = wipe_mesh(flat, screen(), Dir::RevealFromRight, 0.5, TextureId::default());
        assert!(mesh.vertices.is_empty());
        assert!(mesh.indices.is_empty());
    }

    #[test]
    fn a_wipe_that_never_started_paints_nothing() {
        let wipe = Wipe::default();
        assert!(!wipe.is_active());
        assert!(wipe.tex.is_none());
        assert!(wipe.started_at.is_none());
    }

    #[test]
    fn the_wipe_moves_quickly_at_first() {
        assert_eq!(ease(0.0), 0.0);
        assert_eq!(ease(1.0), 1.0);
        assert!(ease(0.25) > 0.25);
        assert!(ease(0.5) < 1.0);
    }
}
