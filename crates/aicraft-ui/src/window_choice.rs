//! 「游戏窗口大小」这一组控件的公共部分。
//!
//! 全局设置页与实例的「游戏设置」页都要问同一个问题：这一份要用多大的窗口。
//! 两边各写一份预设表，迟早会出现「全局写着 2560 × 1440、实例那边没有这一条」
//! 这种自相矛盾；文案也会各改各的。所以八条预设、反查、套用、以及下面那两个
//! 数字框都放在这里，两边只负责决定「改哪一份数据」。
//!
//! 数据本身仍是各存各的：全局在 `Settings`，实例在 `InstanceConfig`，
//! 这里只处理 [`WindowMode`] 与两个 `u32`，不认识任何一个结构体。

use aicraft_core::settings::WindowMode;
use egui::RichText;

use crate::theme;

/// 「游戏窗口大小」下拉框里的条目，顺序就是 [`preset_index`] 的返回值。
///
/// 预设不单独存进配置里——「1280 × 720」和玩家手填的 1280×720 在磁盘上是
/// 同一样东西，界面按数值反查回来即可。这样预设表以后增删也不会让旧配置失配。
pub(crate) const PRESETS: [&str; 8] = [
    "自动",
    "1280 × 720",
    "1600 × 900",
    "1920 × 1080",
    "2560 × 1440",
    "自定义…",
    "最大化",
    "全屏",
];

/// 「自定义…」在 [`PRESETS`] 里的下标。
pub(crate) const CUSTOM_INDEX: usize = 5;

/// 常见分辨率，跟 [`PRESETS`] 里第 1..=4 项一一对应。
const SIZES: [(u32, u32); 4] = [(1280, 720), (1600, 900), (1920, 1080), (2560, 1440)];

/// 下拉框的宽度。两页用同一个值，切换页面时控件不会左右跳。
pub(crate) const COMBO_W: f32 = 300.0;

/// 当前设置对应下拉框里哪一条。
pub(crate) fn preset_index(mode: WindowMode, width: u32, height: u32) -> usize {
    match mode {
        WindowMode::Auto => 0,
        WindowMode::Maximized => PRESETS.len() - 2,
        WindowMode::Fullscreen => PRESETS.len() - 1,
        WindowMode::Fixed => SIZES
            .iter()
            .position(|&(w, h)| w == width && h == height)
            .map(|index| index + 1)
            // 对不上任何一个预设就是玩家自己填的，落到「自定义…」
            .unwrap_or(CUSTOM_INDEX),
    }
}

/// 下拉框收起时显示的那一行文字。
pub(crate) fn text(mode: WindowMode, width: u32, height: u32) -> String {
    let index = preset_index(mode, width, height);
    if index == CUSTOM_INDEX {
        // 自定义：把具体数字写出来，否则收起后看不出到底多大
        return format!("自定义 {} × {}", width, height);
    }
    PRESETS[index].to_string()
}

/// 玩家在下拉框里点了第 `index` 条。
pub(crate) fn apply(mode: &mut WindowMode, width: &mut u32, height: &mut u32, index: usize) {
    // 越界说明下拉框和预设表脱了节，静默落到「最大化」只会让玩家莫名其妙；
    // 调试构建里直接炸出来，正式构建仍按最后一条兜底。
    debug_assert!(index < PRESETS.len(), "preset index {} 超出预设表", index);
    match index {
        // 自动：不动宽高，切回自动之后再选「指定」还是上次那两个数
        0 => *mode = WindowMode::Auto,
        // 四个预设：把手填值也一起写上，切到「自定义」时能接着改
        n if n - 1 < SIZES.len() => {
            let (w, h) = SIZES[n - 1];
            *mode = WindowMode::Fixed;
            *width = w;
            *height = h;
        }
        // 自定义：只切模式，具体数字交给下面两个输入框
        CUSTOM_INDEX => *mode = WindowMode::Fixed,
        // 最后一条是「全屏」，倒数第二条是「最大化」
        n if n == PRESETS.len() - 1 => *mode = WindowMode::Fullscreen,
        _ => *mode = WindowMode::Maximized,
    }
}

/// 画那个下拉框。`id_salt` 两页各用各的，免得两边展开状态串在一起。
pub(crate) fn combo(
    ui: &mut egui::Ui,
    id_salt: &str,
    mode: &mut WindowMode,
    width: &mut u32,
    height: &mut u32,
) -> egui::Response {
    let current = preset_index(*mode, *width, *height);
    let response = theme::combo(
        ui,
        id_salt,
        RichText::new(text(*mode, *width, *height)).size(12.0),
        COMBO_W,
        |ui| {
            for (index, label) in PRESETS.iter().enumerate() {
                if ui.selectable_label(current == index, *label).clicked() {
                    apply(mode, width, height, index);
                }
            }
        },
    );
    theme::hand(response)
}

/// 模式下面那一行说明。没有要说的就返回 `None`。
pub(crate) fn hint(mode: WindowMode) -> Option<&'static str> {
    match mode {
        WindowMode::Fixed => Some("单位：像素；游戏中按 F11 可切换全屏"),
        WindowMode::Maximized => Some("铺满桌面，并保留任务栏区域"),
        WindowMode::Fullscreen => Some("独占全屏，游戏中按 F11 或 Esc 可退出全屏"),
        WindowMode::Auto => None,
    }
}

/// 「指定宽高」时那两个数字框，连同后面那行说明。
///
/// 只画不判断：调用方自己决定要不要在 `WindowMode::Fixed` 时才调。
pub(crate) fn size_inputs(ui: &mut egui::Ui, width: &mut u32, height: &mut u32, enabled: bool) {
    use aicraft_core::instancecfg::{WINDOW_HEIGHT_RANGE, WINDOW_WIDTH_RANGE};
    ui.horizontal(|ui| {
        ui.add_enabled_ui(enabled, |ui| {
            theme::hand(
                ui.add(
                    egui::DragValue::new(width)
                        .range(WINDOW_WIDTH_RANGE)
                        .speed(8.0),
                ),
            );
            ui.label(RichText::new("×").size(12.0).color(theme::TEXT_WEAK));
            theme::hand(
                ui.add(
                    egui::DragValue::new(height)
                        .range(WINDOW_HEIGHT_RANGE)
                        .speed(8.0),
                ),
            );
        });
        if let Some(hint) = hint(WindowMode::Fixed) {
            ui.label(RichText::new(hint).size(10.5).color(theme::TEXT_WEAK));
        }
    });
}
