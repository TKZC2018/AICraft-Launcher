//! 换主题色那一下水花。
//!
//! 换强调色本来是一瞬间的事：点一下色块，全局样式立刻换成新色，整屏同时跳。
//! 这里把它改成「新色从鼠标点下去的地方长出来」——做法是趁画面还是旧色，先把整屏
//! 抓成一张图；装上新色之后，用一张只在圆外有像素的网格把旧画面盖回去，圆每帧变大
//! 一点，旧画面就被从中心蚕食掉一圈。等圆盖过四个角，旧图撤掉，换色结束。
//!
//! 为什么不逐控件插值颜色：强调色在几十个控件里以不同的方式被读到（边框、填充、
//! 文字、阴影），要让它们在同一帧里按位置各走各的进度，等于把 `theme::accent()`
//! 一族全改签名。截图揭示只碰一个地方，而且颜色过渡是百分之百准的。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::epaint::Vertex;
use egui::{Color32, Mesh, Pos2, Rect, TextureId, Vec2};

use crate::theme;

/// 一圈涟漪走完全屏要多久。
pub const DURATION: Duration = Duration::from_millis(480);

/// 截图迟迟不回来就别等了——停在旧色上让人干看着，比动画不好看糟糕得多。
const CAPTURE_TIMEOUT: Duration = Duration::from_millis(250);

/// 圆的边用多少段折线近似。96 段在 800 像素半径上的弦高不到一个像素。
const SEGMENTS: usize = 96;

/// 水花边缘那道亮线的不透明度。
const SPLASH_ALPHA: u8 = 110;

/// 一次换色的全部状态。
pub struct Ripple {
    /// 要换成的颜色；None 表示没在换。
    to: Option<aicraft_core::settings::ThemeColor>,
    /// 圆的起点，也就是鼠标点下去的位置。
    origin: Pos2,
    /// 旧画面。每换一次都换一个新的 Arc，让上一轮还在路上的截图写进废弃的那份里。
    shot: Arc<Mutex<Option<egui::ColorImage>>>,
    tex: Option<egui::TextureHandle>,
    /// 什么时候叫的截图，用来兜底超时。
    asked_at: Option<Instant>,
    /// 涟漪从哪一刻开始算。按帧累加，切后台再回来不会一步跳完。
    started_at: Option<theme::Clock>,
    /// 新色已经装上了没。装上之前画面还是旧色，什么都不用画。
    installed: bool,
}

impl Default for Ripple {
    fn default() -> Self {
        Self {
            to: None,
            origin: Pos2::ZERO,
            shot: Arc::new(Mutex::new(None)),
            tex: None,
            asked_at: None,
            started_at: None,
            installed: false,
        }
    }
}

impl Ripple {
    /// 点了一个新颜色：抓一张旧画面，把新色排在下一帧装上。
    ///
    /// 在动画关掉的时候这里很干脆：当场换色，不留任何状态。
    pub fn begin(&mut self, ctx: &egui::Context, origin: Pos2, to: aicraft_core::settings::ThemeColor) {
        if !theme::animations_on() {
            theme::install(ctx, to);
            self.clear();
            return;
        }
        self.clear();
        self.to = Some(to);
        self.origin = origin;
        self.asked_at = Some(Instant::now());
        // 换一个新的槽：上一轮如果还在等截图，它的回调用的是旧 Arc，回来也落不进来。
        self.shot = Arc::new(Mutex::new(None));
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

    /// 每帧叫一次。返回 true 表示还得继续画（还要重绘）。
    pub fn poll(&mut self, ctx: &egui::Context) -> bool {
        let Some(to) = self.to else { return false };
        if !self.installed {
            let image = self.shot.lock().ok().and_then(|mut slot| slot.take());
            if let Some(image) = image {
                self.tex = Some(ctx.load_texture(
                    "aicraft-theme-ripple",
                    image,
                    egui::TextureOptions::LINEAR,
                ));
                self.settle(ctx, to);
            } else if self.asked_at.is_some_and(|at| at.elapsed() > CAPTURE_TIMEOUT) {
                // 截图没回来（有些环境就不给）：直接换色，别让人对着旧色发呆。
                self.settle(ctx, to);
            } else {
                return true;
            }
        }
        // 钟在 `poll` 里推进：它每帧都会被叫一次，`paint` 可能因为别处提前
        // 返回而漏掉一帧，靠它推就会卡住不结束。
        let Some(clock) = self.started_at.as_mut() else {
            self.clear();
            return false;
        };
        if clock.tick(ctx) < DURATION.as_secs_f32() {
            return true;
        }
        self.clear();
        false
    }

    /// 把新色装上，开始计时。手里没有旧画面就不放动画，装完即止。
    fn settle(&mut self, ctx: &egui::Context, to: aicraft_core::settings::ThemeColor) {
        theme::install(ctx, to);
        self.installed = true;
        self.started_at = if self.tex.is_some() {
            Some(theme::Clock::new())
        } else {
            None
        };
    }

    fn clear(&mut self) {
        self.to = None;
        self.tex = None;
        self.asked_at = None;
        self.started_at = None;
        self.installed = false;
    }

    /// 正在换色吗。只在测试里问：界面那边看 `poll` 的返回值就够了。
    #[cfg(test)]
    pub fn is_active(&self) -> bool {
        self.to.is_some()
    }

    /// 画那一圈正在退去的旧画面。
    pub fn paint(&self, ctx: &egui::Context) {
        if !self.installed {
            return;
        }
        let (Some(tex), Some(clock)) = (&self.tex, self.started_at) else {
            return;
        };
        let t = clock.elapsed() / DURATION.as_secs_f32();
        if t >= 1.0 {
            return;
        }
        let rect = ctx.content_rect();
        let far = max_radius(rect, self.origin);
        let radius = radius_at(t, far);
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::unique("aicraft-theme-ripple"),
        ));
        if radius <= 0.5 {
            // 圆还没有大小：整屏都还是旧画面，直接铺图。
            painter.image(tex.id(), rect, uv_full(), Color32::WHITE);
            return;
        }
        painter.add(egui::Shape::mesh(ring_mesh(rect, self.origin, radius, tex.id())));
        let edge = theme::accent_fill();
        painter.circle_stroke(
            self.origin,
            radius,
            egui::Stroke::new(
                2.0,
                Color32::from_rgba_unmultiplied(edge.r(), edge.g(), edge.b(), SPLASH_ALPHA),
            ),
        );
    }
}

/// 整张纹理的 uv。
fn uv_full() -> Rect {
    Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0))
}

/// 从起点到窗口最远那个角的距离，也就是涟漪要走到多远。
pub fn max_radius(rect: Rect, origin: Pos2) -> f32 {
    let corners = [
        rect.left_top(),
        rect.right_top(),
        rect.left_bottom(),
        rect.right_bottom(),
    ];
    corners
        .iter()
        .map(|corner| origin.distance(*corner))
        .fold(0.0, f32::max)
}

/// 进度 → 半径。先快后慢：水花刚溅开时冲得最快，远到边上了自然慢下来。
pub fn radius_at(t: f32, far: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let eased = 1.0 - (1.0 - t) * (1.0 - t) * (1.0 - t);
    far * eased
}

/// 一张只在圆外有像素的网格：内圈贴着圆，外圈推到能把整个窗口包住的地方。
///
/// 三角形的 uv 按位置算，所以贴上去就是原样的旧画面，缩放多少都对得上。
pub fn ring_mesh(rect: Rect, origin: Pos2, radius: f32, texture: TextureId) -> Mesh {
    let mut mesh = Mesh::with_texture(texture);
    let far = max_radius(rect, origin);
    if far <= 0.0 {
        return mesh;
    }
    // 外圈多推 2%：96 段折线的内接多边形在弦上会往回收一点点，
    // 正好卡在半径上时会从角上漏出一条缝。
    let outer = far * 1.02;
    let inner = radius.clamp(0.0, far);
    let width = rect.width().max(1.0);
    let height = rect.height().max(1.0);
    let push = |pos: Pos2, mesh: &mut Mesh| -> u32 {
        let index = mesh.vertices.len() as u32;
        let uv = Pos2::new((pos.x - rect.left()) / width, (pos.y - rect.top()) / height);
        mesh.vertices.push(Vertex {
            pos,
            uv,
            color: Color32::WHITE,
        });
        index
    };
    for step in 0..=SEGMENTS {
        let angle = std::f32::consts::TAU * (step as f32) / (SEGMENTS as f32);
        let dir = Vec2::angled(angle);
        push(origin + dir * inner, &mut mesh);
        push(origin + dir * outer, &mut mesh);
        if step > 0 {
            let (inner_prev, outer_prev) = (2 * step as u32 - 2, 2 * step as u32 - 1);
            let (inner_cur, outer_cur) = (2 * step as u32, 2 * step as u32 + 1);
            mesh.indices.extend_from_slice(&[inner_prev, outer_prev, inner_cur]);
            mesh.indices.extend_from_slice(&[outer_prev, outer_cur, inner_cur]);
        }
    }
    mesh
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen() -> Rect {
        Rect::from_min_size(Pos2::new(0.0, 0.0), Vec2::new(900.0, 620.0))
    }

    #[test]
    fn the_wave_starts_at_the_click_and_ends_past_every_corner() {
        let rect = screen();
        let origin = rect.center();
        let far = max_radius(rect, origin);
        assert_eq!(radius_at(0.0, far), 0.0);
        assert_eq!(radius_at(1.0, far), far);
        // 中心出发要走半个对角线才到得了角上。
        assert!((far - rect.size().length() / 2.0).abs() < 0.01);
    }

    #[test]
    fn the_wave_front_covers_more_ground_early_on() {
        let far = 500.0;
        let quarter = radius_at(0.25, far);
        assert!(quarter > far * 0.25 + 50.0, "前四分之一就该走过四成以上，实际 {}", quarter);
        // 但也不能一开始就冲完。
        assert!(quarter < far * 0.75);
        assert!(radius_at(0.5, far) > quarter);
    }

    #[test]
    fn the_far_corner_decides_how_far_the_wave_runs() {
        let rect = screen();
        let corner = max_radius(rect, rect.left_top());
        assert!((corner - rect.size().length()).abs() < 0.01);
        // 从角上起涟漪，要一直跑到对面的角。
        assert!(corner > max_radius(rect, rect.center()));
    }

    #[test]
    fn the_ring_is_outside_the_circle_only() {
        let rect = screen();
        let origin = Pos2::new(120.0, 90.0);
        let mesh = ring_mesh(rect, origin, 40.0, TextureId::default());
        assert_eq!(mesh.vertices.len(), (SEGMENTS + 1) * 2);
        assert_eq!(mesh.indices.len(), SEGMENTS * 6);
        let far = max_radius(rect, origin);
        for pair in 0..=SEGMENTS {
            let inner = mesh.vertices[pair * 2].pos;
            let outer = mesh.vertices[pair * 2 + 1].pos;
            assert!((inner.distance(origin) - 40.0).abs() < 0.01);
            assert!((outer.distance(origin) - far * 1.02).abs() < 0.01);
        }
    }

    #[test]
    fn a_fresh_ring_is_pulled_all_the_way_into_the_click_point() {
        let rect = screen();
        let origin = Pos2::new(200.0, 150.0);
        let mesh = ring_mesh(rect, origin, 0.0, TextureId::default());
        for pair in 0..=SEGMENTS {
            assert_eq!(mesh.vertices[pair * 2].pos, origin);
        }
    }

    #[test]
    fn the_uv_follows_the_position_on_screen() {
        let rect = screen();
        let mesh = ring_mesh(rect, Pos2::new(100.0, 100.0), 20.0, TextureId::default());
        // 旧画面是按「整屏」贴的：顶点落在哪里，取样点就得跟到哪里，
        // 否则涟漪里的旧界面会被拉歪，越靠边越明显。
        for vertex in &mesh.vertices {
            let expect_x = (vertex.pos.x - rect.left()) / rect.width();
            let expect_y = (vertex.pos.y - rect.top()) / rect.height();
            assert!((vertex.uv.x - expect_x).abs() < 1e-4);
            assert!((vertex.uv.y - expect_y).abs() < 1e-4);
        }
    }

    #[test]
    fn a_ripple_that_never_started_paints_nothing() {
        let ripple = Ripple::default();
        assert!(!ripple.is_active());
        assert!(ripple.tex.is_none());
        assert!(!ripple.installed);
    }
}
