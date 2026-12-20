//! 账户页「离线皮肤」面板：选来源、取图、预览、保存。
//!
//! 这里只管界面与草稿状态；贴图与配置的读写、按名查询、版本适用范围都在
//! `aicraft_core::offline_skin`。草稿与「已保存」分开：只有写盘成功才会
//! 更新 `saved_config` 与预览，写盘失败只留下错误提示，内存里的状态原样不动。

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};

use aicraft_core::offline_skin::{self, OfficialSkin, SkinConfig, Source};
use aicraft_core::skinservice::Variant;

use crate::theme;
use crate::wardrobe;

/// 一帧里按下按钮后交给 `main` 处理的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// 已保存到磁盘：带上离线账户 UUID，`main` 据此刷新账号头像纹理。
    Saved(String),
    /// 玩家要挑一张本地皮肤图，由 `main` 打开文件选择框再喂回 `set_custom`。
    PickImage,
}

/// 面板顶部那句版本范围提示。范围文案取自 core，与启动日志同源，避免两处口径漂移。
pub fn hint_text() -> String {
    format!(
        "离线皮肤仅自己可见，支持 {} 版本；其余版本仍显示原版默认皮肤。",
        offline_skin::SUPPORTED_VERSIONS
    )
}

/// 自定义来源里「选择图片…」旁边那行状态文字。
///
/// 刚挑了新文件就说文件名；没有新路径但手上有图片（从已保存配置回填时
/// `custom_path` 就是空的）就说正在使用已保存的图片；两者都没有才是尚未选择。
fn custom_pick_label(custom_path: Option<&Path>, has_png: bool) -> String {
    match custom_path
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
    {
        Some(file) => format!("已选：{}", file),
        None if has_png => "正在使用已保存的图片".to_string(),
        None => "尚未选择 PNG 图片".to_string(),
    }
}

/// 面板状态。
pub struct Panel {
    /// 当前面板对应的离线账户（UUID 由草稿里的玩家名派生）。
    uuid: Option<String>,
    name: String,
    /// 磁盘上已保存的配置；没有就是未设置。
    saved_config: Option<SkinConfig>,
    /// 草稿里的选择。
    source: Source,
    official_name: String,
    /// 已取回（或从已保存的配置里恢复）的正版皮肤。
    official: Option<OfficialSkin>,
    /// 正版皮肤后台取图：请求序号 + 接收端。
    official_rx: Option<(u64, Receiver<Result<OfficialSkin, String>>)>,
    official_seq: u64,
    custom_png: Option<Vec<u8>>,
    custom_variant: Variant,
    custom_path: Option<PathBuf>,
    /// 预览：与草稿同步刷新，只有保存成功才等于「已落盘」。
    preview_png: Option<Vec<u8>>,
    preview_variant: Variant,
    preview_aspect: f32,
    preview_tex: Option<egui::TextureHandle>,
    preview_rev: u64,
    tex_rev: u64,
    error: Option<String>,
    notice: Option<String>,
    random_seed: u64,
    dirty: bool,
}

impl Default for Panel {
    fn default() -> Self {
        Self::new()
    }
}

impl Panel {
    pub fn new() -> Panel {
        Panel {
            uuid: None,
            name: String::new(),
            saved_config: None,
            source: Source::Random,
            official_name: String::new(),
            official: None,
            official_rx: None,
            official_seq: 0,
            custom_png: None,
            custom_variant: Variant::Classic,
            custom_path: None,
            preview_png: None,
            preview_variant: Variant::Classic,
            preview_aspect: 1.0,
            preview_tex: None,
            preview_rev: 0,
            tex_rev: 0,
            error: None,
            notice: None,
            random_seed: 0,
            dirty: false,
        }
    }

    /// 删除账号后调用：若面板正对着它，清掉归属，下一帧按草稿重新加载。
    pub fn forget(&mut self, uuid: &str) {
        if self.uuid.as_deref() == Some(uuid) {
            self.uuid = None;
            self.reset_state();
        }
    }

    fn reset_state(&mut self) {
        self.official_seq += 1;
        self.official_rx = None;
        self.official = None;
        self.custom_png = None;
        self.custom_variant = Variant::Classic;
        self.custom_path = None;
        self.saved_config = None;
        self.source = Source::Random;
        self.official_name.clear();
        self.preview_tex = None;
        self.error = None;
        self.notice = None;
        self.dirty = false;
        self.refresh_preview();
    }

    /// 目标变了就按磁盘上的已保存配置重填草稿；没变只同步一下显示的名字。
    pub fn sync(&mut self, accounts_dir: &Path, target: Option<(&str, &str)>) {
        let uuid = target.map(|(u, _)| u.to_string());
        if self.uuid == uuid {
            if let Some((_, name)) = target {
                self.name = name.to_string();
            }
            return;
        }
        self.reset_state();
        self.uuid = uuid;
        self.name = target.map(|(_, n)| n.to_string()).unwrap_or_default();
        self.random_seed = offline_skin::fresh_seed(self.uuid.as_deref().unwrap_or(""));
        // 未保存的随机预览要和这颗种子对应：点「保存皮肤」时落盘的就是眼前这张。
        self.refresh_preview();
        let Some((uuid, _)) = target else {
            return;
        };
        let Some(config) = offline_skin::load(accounts_dir, uuid) else {
            return;
        };
        let Some(png) = offline_skin::load_png(accounts_dir, uuid) else {
            self.error = Some("已保存的皮肤贴图丢失，请重新选择并保存。".to_string());
            return;
        };
        self.source = config.source;
        self.official_name = config.official_name.clone();
        match config.source {
            Source::Random => {
                self.random_seed = aicraft_core::skin::DEFAULT_SKINS
                    .iter()
                    .position(|skin| skin.png == png.as_slice())
                    .map(|index| index as u64)
                    .unwrap_or(0);
            }
            Source::Official => {
                self.official = Some(OfficialSkin {
                    id: String::new(),
                    name: config.official_name.clone(),
                    png: png.clone(),
                    variant: config.variant,
                });
            }
            Source::Custom => {
                self.custom_png = Some(png.clone());
                self.custom_variant = config.variant;
            }
            Source::Steve | Source::Alex => {}
        }
        self.saved_config = Some(config);
        self.refresh_preview();
    }

    /// 换一个来源：随机会立刻抽一张新的预览。
    pub fn select_source(&mut self, source: Source) {
        if self.source == source {
            return;
        }
        self.source = source;
        self.error = None;
        self.notice = None;
        self.dirty = true;
        if source == Source::Random {
            self.random_seed = offline_skin::fresh_seed(self.uuid.as_deref().unwrap_or(""));
        }
        self.refresh_preview();
    }

    /// 正版玩家名输入框改了字：之前取回的结果若对不上新名字就作废。
    pub fn set_official_name(&mut self, text: String) {
        self.official_name = text;
        let typed = self.official_name.trim();
        if let Some(fetched) = &self.official
            && !fetched.name.eq_ignore_ascii_case(typed)
        {
            self.official = None;
        }
        if self.source == Source::Official {
            self.dirty = true;
            self.error = None;
            self.notice = None;
            self.refresh_preview();
        }
    }

    /// 自定义皮肤的手臂模型；64×32 的旧皮肤没有细臂可选。
    pub fn set_custom_variant(&mut self, variant: Variant) {
        if self.source != Source::Custom {
            return;
        }
        if variant == Variant::Slim
            && self
                .custom_png
                .as_deref()
                .and_then(|png| aicraft_core::skinservice::check_skin_png(png).ok())
                .map(|shape| shape.height != 64)
                .unwrap_or(false)
        {
            self.error = Some("64×32 的旧版皮肤只能使用经典模型。".to_string());
            return;
        }
        if self.custom_variant != variant {
            self.custom_variant = variant;
            self.dirty = true;
            self.notice = None;
            self.refresh_preview();
        }
    }

    /// 接收文件选择框挑回来的 PNG。校验不过就只留错误提示，原有状态不动。
    pub fn set_custom(&mut self, path: &Path, bytes: Vec<u8>) {
        match aicraft_core::skinservice::check_skin_png(&bytes) {
            Ok(shape) => {
                if shape.height == 32 {
                    self.custom_variant = Variant::Classic;
                }
                self.custom_png = Some(bytes);
                self.custom_path = Some(path.to_path_buf());
                self.error = None;
                self.notice = None;
                self.dirty = true;
                if self.source != Source::Custom {
                    self.source = Source::Custom;
                }
                self.refresh_preview();
            }
            Err(e) => {
                self.error = Some(format!("无法使用这张图片：{}", e));
                self.notice = None;
            }
        }
    }

    /// 从面板外塞一条错误提示（文件选择框打不开、读文件失败等）。
    pub fn set_error(&mut self, message: String) {
        self.error = Some(message);
        self.notice = None;
    }

    /// 正版皮肤正在后台取图。
    pub fn is_fetching(&self) -> bool {
        self.official_rx.is_some()
    }

    /// 当前请求序号（测试用）。
    #[cfg(test)]
    pub fn official_seq(&self) -> u64 {
        self.official_seq
    }

    /// 按玩家名查 UUID、读档案、下载贴图；结果由 [`Panel::poll`] 收回。
    pub fn refresh_official(&mut self) {
        let name = self.official_name.trim().to_string();
        if !offline_skin::valid_player_name(&name) {
            self.error = Some(if name.is_empty() {
                "请先输入正版玩家名。".to_string()
            } else {
                "正版玩家名应为 3 至 16 位字母、数字或下划线。".to_string()
            });
            self.notice = None;
            return;
        }
        self.official_seq += 1;
        let seq = self.official_seq;
        let (tx, rx) = std::sync::mpsc::channel();
        self.official_rx = Some((seq, rx));
        self.error = None;
        self.notice = None;
        std::thread::spawn(move || {
            let http = aicraft_core::auth::CurlHttp;
            let _ = tx.send(offline_skin::lookup_official(&http, &name));
        });
    }

    /// 收回后台取图的结果。
    pub fn poll(&mut self, ctx: &egui::Context) {
        let ready = match &self.official_rx {
            Some((_, rx)) => match rx.try_recv() {
                Ok(result) => Some((true, Some(result))),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some((true, None)),
            },
            None => None,
        };
        let Some((_, result)) = ready else {
            return;
        };
        let seq = self.official_rx.take().map(|(seq, _)| seq).unwrap_or(0);
        match result {
            Some(result) => self.apply_official(seq, result),
            None => {
                self.error = Some("正版皮肤查询意外中断，请重试。".to_string());
                self.notice = None;
            }
        }
        ctx.request_repaint();
    }

    /// 落地一次取图结果。序号对不上（换了账户或又点了一次刷新）就丢掉。
    pub fn apply_official(&mut self, seq: u64, result: Result<OfficialSkin, String>) {
        if seq != self.official_seq {
            return;
        }
        match result {
            Ok(skin) => {
                self.official_name = skin.name.clone();
                self.official = Some(skin);
                self.error = None;
                if self.source == Source::Official {
                    self.notice = Some("已获取正版皮肤，点击「保存皮肤」后生效。".to_string());
                    self.dirty = true;
                    self.refresh_preview();
                }
            }
            Err(e) => {
                self.error = Some(e);
                self.notice = None;
            }
        }
    }

    /// 「刷新」：正版皮肤重新查询、随机换一张、自定义重读文件。
    pub fn refresh(&mut self, _accounts_dir: &Path) {
        match self.source {
            Source::Official => self.refresh_official(),
            Source::Random => {
                self.random_seed = offline_skin::fresh_seed(self.uuid.as_deref().unwrap_or(""));
                self.error = None;
                self.notice = Some("已换一张随机皮肤，点击「保存皮肤」后生效。".to_string());
                self.dirty = true;
                self.refresh_preview();
            }
            Source::Custom => {
                if let Some(path) = self.custom_path.clone() {
                    match std::fs::read(&path) {
                        Ok(bytes) => {
                            self.set_custom(&path, bytes);
                            if self.error.is_none() {
                                self.notice = Some("已重新读取所选图片。".to_string());
                            }
                        }
                        Err(e) => {
                            self.error = Some(format!("无法读取所选图片：{}", e));
                            self.notice = None;
                        }
                    }
                } else if self.custom_png.is_some() {
                    self.notice = Some("当前显示的是已保存的自定义皮肤。".to_string());
                } else {
                    self.notice = Some("请先选择一张 PNG 皮肤图片。".to_string());
                }
            }
            Source::Steve | Source::Alex => {
                self.notice = Some(format!("{} 为内置皮肤，无需刷新。", self.source.label()));
            }
        }
    }

    /// 把草稿落盘。成功才更新 `saved_config`、预览与提示；失败只留下错误。
    pub fn save(&mut self, accounts_dir: &Path) -> Result<String, String> {
        let Some(uuid) = self.uuid.clone() else {
            let e = "请先在上方输入并使用一个离线玩家名。".to_string();
            self.error = Some(e.clone());
            self.notice = None;
            return Err(e);
        };
        let prepared = match self.source {
            Source::Random | Source::Steve | Source::Alex => {
                offline_skin::builtin_skin(self.source, self.random_seed)
                    .map(|(png, variant)| {
                        (
                            png.to_vec(),
                            variant,
                            SkinConfig {
                                source: self.source,
                                official_name: String::new(),
                                variant,
                            },
                        )
                    })
                    .ok_or_else(|| "内置皮肤缺失。".to_string())
            }
            Source::Official => {
                let typed = self.official_name.trim();
                if !offline_skin::valid_player_name(typed) {
                    Err("正版玩家名应为 3 至 16 位字母、数字或下划线。".to_string())
                } else {
                    match &self.official {
                        Some(skin) if skin.name.eq_ignore_ascii_case(typed) => {
                            Ok((skin.png.clone(), skin.variant, SkinConfig {
                                source: Source::Official,
                                official_name: skin.name.clone(),
                                variant: skin.variant,
                            }))
                        }
                        _ => Err("请先点击「刷新」获取该正版玩家的皮肤。".to_string()),
                    }
                }
            }
            Source::Custom => match &self.custom_png {
                Some(png) => {
                    match aicraft_core::skinservice::check_skin_png(png) {
                        Ok(shape) => {
                            let variant = if shape.height == 32 {
                                Variant::Classic
                            } else {
                                self.custom_variant
                            };
                            Ok((png.clone(), variant, SkinConfig {
                                source: Source::Custom,
                                official_name: String::new(),
                                variant,
                            }))
                        }
                        Err(e) => Err(e),
                    }
                }
                None => Err("请先选择一张 64×64 或 64×32 的 PNG 皮肤图片。".to_string()),
            },
        };
        let result = match prepared {
            Ok((png, variant, config)) => offline_skin::save(accounts_dir, &uuid, &config, &png)
                .map(|()| (png, variant, config)),
            Err(e) => Err(e),
        };
        match result {
            Ok((png, variant, config)) => {
                if config.source == Source::Custom {
                    self.custom_variant = variant;
                }
                if config.source == Source::Official {
                    self.official_name = config.official_name.clone();
                }
                self.saved_config = Some(config);
                self.preview_png = Some(png);
                self.dirty = false;
                self.error = None;
                self.notice = Some("皮肤已保存。".to_string());
                self.refresh_preview();
                Ok(uuid)
            }
            Err(e) => {
                self.error = Some(e.clone());
                self.notice = None;
                Err(e)
            }
        }
    }

    fn refresh_preview(&mut self) {
        self.preview_rev += 1;
        let (png, variant) = match self.source {
            Source::Random | Source::Steve | Source::Alex => {
                match offline_skin::builtin_skin(self.source, self.random_seed) {
                    Some((png, variant)) => (Some(png.to_vec()), variant),
                    None => (None, Variant::Classic),
                }
            }
            Source::Official => match &self.official {
                Some(skin) => (Some(skin.png.clone()), skin.variant),
                None => (None, Variant::Classic),
            },
            Source::Custom => (self.custom_png.clone(), self.custom_variant),
        };
        self.preview_aspect = png
            .as_deref()
            .and_then(|bytes| aicraft_core::png::decode(bytes).ok())
            .map(|image| {
                if image.height == 0 {
                    1.0
                } else {
                    image.width as f32 / image.height as f32
                }
            })
            .unwrap_or(1.0);
        self.preview_png = png;
        self.preview_variant = variant;
    }

    fn ensure_texture(&mut self, ctx: &egui::Context) {
        if self.tex_rev == self.preview_rev {
            return;
        }
        self.tex_rev = self.preview_rev;
        self.preview_tex = self
            .preview_png
            .as_deref()
            .and_then(|png| aicraft_core::png::decode(png).ok())
            .map(|image| {
                let color = egui::ColorImage::from_rgba_unmultiplied(
                    [image.width, image.height],
                    &image.rgba,
                );
                ctx.load_texture(
                    format!("offline-skin-preview-{}", self.preview_rev),
                    color,
                    egui::TextureOptions::NEAREST,
                )
            });
    }

    /// 画面板并处理这一帧的点击。独立成卡（「离线账户」页用）：目标可以还没有
    /// 对应的离线账户，此时只给一句提示。
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        accounts_dir: &Path,
        target: Option<(&str, &str)>,
    ) -> Option<Outcome> {
        self.sync(accounts_dir, target);
        self.ensure_texture(ctx);
        let mut outcome = None;
        theme::card().show(ui, |ui| {
            outcome = self.ui_content(ui, accounts_dir);
        });
        outcome
    }

    /// 内嵌在别的卡片里（「已保存账户」页离线账户卡片的展开区）：不套外层卡片
    /// 与阴影，标题、状态、提示、控件与提示语与独立面板是同一份内容。目标恒是
    /// 一个已保存的离线账户，按它的 UUID 与名字从磁盘回填。
    pub fn ui_inline(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        accounts_dir: &Path,
        uuid: &str,
        name: &str,
    ) -> Option<Outcome> {
        self.sync(accounts_dir, Some((uuid, name)));
        self.ensure_texture(ctx);
        self.ui_content(ui, accounts_dir)
    }

    /// 面板内容（不含外层卡片）：独立面板与卡片内嵌版共用同一份控件与提示语，
    /// 免得两处口径漂移。
    fn ui_content(&mut self, ui: &mut egui::Ui, accounts_dir: &Path) -> Option<Outcome> {
        ui.set_min_width(ui.available_width());
        let mut outcome = None;
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("离线皮肤")
                    .size(13.0)
                    .strong()
                    .color(theme::TEXT),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let status = if self.dirty {
                    "有未保存的更改".to_string()
                } else if let Some(config) = &self.saved_config {
                    format!(
                        "已保存：{} · {}模型",
                        config.source.label(),
                        config.variant.label()
                    )
                } else {
                    "尚未设置".to_string()
                };
                ui.label(
                    egui::RichText::new(status)
                        .size(11.0)
                        .color(theme::TEXT_FAINT),
                );
            });
        });
        ui.add_space(3.0);
        ui.label(
            egui::RichText::new(hint_text())
            .size(11.0)
            .color(theme::TEXT_WEAK),
        );
        ui.add_space(9.0);

        if self.uuid.is_none() {
            ui.label(
                egui::RichText::new("在上方输入离线玩家名后，可在此设置该账户的皮肤。")
                    .size(11.5)
                    .color(theme::TEXT_FAINT),
            );
            return None;
        }
        ui.label(
            egui::RichText::new(format!("应用于离线玩家名「{}」", self.name))
                .size(11.0)
                .color(theme::TEXT_FAINT),
        );
        ui.add_space(8.0);

        let mut picked_source: Option<Source> = None;
        let mut name_edited = false;
        let mut picked_variant: Option<Variant> = None;
        let mut ask_pick = false;
        let mut do_refresh = false;
        let mut do_save = false;

        ui.horizontal_top(|ui| {
            let (rect, _) = ui.allocate_exact_size(
                wardrobe::skin_preview_size(),
                egui::Sense::hover(),
            );
            let tex = self.preview_tex.as_ref().map(|t| t.id());
            wardrobe::skin_preview(ui.painter(), rect, tex, &self.name, self.preview_aspect);
            ui.add_space(14.0);
            ui.vertical(|ui| {
                ui.set_min_width(ui.available_width().max(200.0));
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    ui.spacing_mut().item_spacing.y = 6.0;
                    for source in Source::ALL {
                        if theme::radio(ui, self.source == source, source.label()).clicked() {
                            picked_source = Some(source);
                        }
                    }
                });
                match self.source {
                    Source::Official => {
                        ui.add_space(8.0);
                        ui.label(
                            egui::RichText::new("正版玩家名")
                                .size(11.0)
                                .color(theme::TEXT_FAINT),
                        );
                        ui.add_space(3.0);
                        let mut resp = ui.add(
                            egui::TextEdit::singleline(&mut self.official_name)
                                .hint_text("输入正版玩家名")
                                .desired_width(f32::INFINITY),
                        );
                        if resp.changed() {
                            name_edited = true;
                        }
                        theme::input_menu(&mut resp, &mut self.official_name, false);
                        if self.is_fetching() {
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::Spinner::new()
                                        .size(12.0)
                                        .color(theme::accent_fill()),
                                );
                                ui.label(
                                    egui::RichText::new("正在获取正版皮肤…")
                                        .size(11.0)
                                        .color(theme::TEXT_WEAK),
                                );
                            });
                        } else if self.official.is_none() {
                            ui.add_space(4.0);
                            ui.label(
                                egui::RichText::new("输入正版玩家名后点击「刷新」获取皮肤。")
                                    .size(11.0)
                                    .color(theme::TEXT_FAINT),
                            );
                        }
                    }
                    Source::Custom => {
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if theme::small_ghost_button(ui, "选择图片…", true, 96.0).clicked()
                            {
                                ask_pick = true;
                            }
                            ui.add_space(8.0);
                            let label = custom_pick_label(
                                self.custom_path.as_deref(),
                                self.custom_png.is_some(),
                            );
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(label)
                                        .size(11.0)
                                        .color(theme::TEXT_WEAK),
                                )
                                .truncate(),
                            );
                        });
                        if let Some(png) = &self.custom_png {
                            let shape = aicraft_core::skinservice::check_skin_png(png).ok();
                            if shape.map(|s| s.height == 64).unwrap_or(false) {
                                ui.add_space(6.0);
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 0.0;
                                    ui.label(
                                        egui::RichText::new("手臂模型")
                                            .size(11.0)
                                            .color(theme::TEXT_FAINT),
                                    );
                                    for option in [Variant::Classic, Variant::Slim] {
                                        ui.add_space(14.0);
                                        if theme::radio(
                                            ui,
                                            self.custom_variant == option,
                                            option.label(),
                                        )
                                        .clicked()
                                        {
                                            picked_variant = Some(option);
                                        }
                                    }
                                });
                            } else if shape.is_some() {
                                ui.add_space(4.0);
                                ui.label(
                                    egui::RichText::new("64×32 的旧版皮肤使用经典模型。")
                                        .size(11.0)
                                        .color(theme::TEXT_FAINT),
                                );
                            }
                        } else {
                            ui.add_space(4.0);
                            ui.label(
                                egui::RichText::new("支持 64×64 或 64×32 的 PNG 皮肤图片。")
                                    .size(11.0)
                                    .color(theme::TEXT_FAINT),
                            );
                        }
                    }
                    Source::Random => {
                        ui.add_space(8.0);
                        ui.label(
                            egui::RichText::new(
                                "从 18 张内置原版默认皮肤中随机选择一张，保存后固定下来。",
                            )
                            .size(11.0)
                            .color(theme::TEXT_FAINT),
                        );
                    }
                    Source::Steve | Source::Alex => {
                        ui.add_space(8.0);
                        ui.label(
                            egui::RichText::new(format!(
                                "使用内置的{}默认皮肤。",
                                self.source.label()
                            ))
                            .size(11.0)
                            .color(theme::TEXT_FAINT),
                        );
                    }
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if theme::small_primary_button(ui, "保存皮肤", !self.is_fetching(), 96.0)
                        .clicked()
                    {
                        do_save = true;
                    }
                    let refresh_enabled = match self.source {
                        Source::Official => !self.is_fetching(),
                        Source::Random | Source::Custom => true,
                        Source::Steve | Source::Alex => false,
                    };
                    if theme::small_ghost_button(ui, "刷新", refresh_enabled, 72.0).clicked() {
                        do_refresh = true;
                    }
                    if self.is_fetching() {
                        ui.add(egui::Spinner::new().size(13.0).color(theme::accent_fill()));
                    }
                });
            });
        });

        if let Some(msg) = &self.error {
            ui.add_space(8.0);
            ui.label(egui::RichText::new(msg).size(11.0).color(theme::DANGER));
        } else if let Some(msg) = &self.notice {
            ui.add_space(8.0);
            ui.label(egui::RichText::new(msg).size(11.0).color(theme::TEXT_WEAK));
        }

        // 闭包结束前把这一帧按下的动作落回状态机。
        if let Some(source) = picked_source {
            self.select_source(source);
        }
        if name_edited {
            let text = self.official_name.clone();
            self.set_official_name(text);
        }
        if let Some(variant) = picked_variant {
            self.set_custom_variant(variant);
        }
        if do_refresh {
            self.refresh(accounts_dir);
        }
        if ask_pick {
            outcome = Some(Outcome::PickImage);
        }
        if do_save && let Ok(uuid) = self.save(accounts_dir) {
            outcome = Some(Outcome::Saved(uuid));
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "aicraft-offline-skin-ui-{}-{}",
            tag,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 与核心测试同款：RGBA8、不滤波的 PNG（存储块，不压缩）。
    fn skin_png(width: usize, height: usize) -> Vec<u8> {
        let mut raw = Vec::new();
        for _ in 0..height {
            raw.push(0);
            raw.extend(std::iter::repeat_n(0u8, width * 4));
        }
        let mut zlib = vec![0x78, 0x01];
        let mut rest = raw.as_slice();
        while !rest.is_empty() {
            let take = rest.len().min(65535);
            let (chunk, tail) = rest.split_at(take);
            let last = if tail.is_empty() { 1u8 } else { 0u8 };
            zlib.push(last);
            let len = chunk.len() as u16;
            zlib.extend_from_slice(&len.to_le_bytes());
            zlib.extend_from_slice(&(!len).to_le_bytes());
            zlib.extend_from_slice(chunk);
            rest = tail;
        }
        zlib.extend_from_slice(&[0, 0, 0, 0]);
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&(width as u32).to_be_bytes());
        ihdr.extend_from_slice(&(height as u32).to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        push_chunk(&mut out, b"IHDR", &ihdr);
        push_chunk(&mut out, b"IDAT", &zlib);
        push_chunk(&mut out, b"IEND", &[]);
        out
    }

    /// 和核心解码器的测试同款：长度 + 类型 + 内容 + CRC 占位（解码器不验 CRC）。
    fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out.extend_from_slice(&[0, 0, 0, 0]);
    }

    fn target<'a>(uuid: &'a str, name: &'a str) -> Option<(&'a str, &'a str)> {
        Some((uuid, name))
    }

    #[test]
    fn the_panel_hint_uses_the_short_1_16_plus_wording() {
        let hint = hint_text();
        assert_eq!(
            hint,
            "离线皮肤仅自己可见，支持 1.16+ 版本；其余版本仍显示原版默认皮肤。"
        );
        assert_eq!(
            hint,
            format!(
                "离线皮肤仅自己可见，支持 {} 版本；其余版本仍显示原版默认皮肤。",
                aicraft_core::offline_skin::SUPPORTED_VERSIONS
            )
        );
        assert!(hint.contains("1.16+"), "提示应写 1.16+：{}", hint);
        // 界面只写简洁的 1.16+，不再逐段列举，也不再用旧的「26.x」口径。
        for old in ["1.21.8", "1.21.9", "26.2", "26.3", "26.x", "及以上"] {
            assert!(!hint.contains(old), "提示不应再出现 {}：{}", old, hint);
        }
        assert!(!hint.contains('!') && !hint.contains('！'), "提示不用感叹号：{}", hint);
    }

    #[test]
    fn steve_and_alex_save_the_expected_builtin_png_and_model() {
        let dir = temp_dir("builtin");
        let mut panel = Panel::new();
        panel.sync(&dir, target("offline-a", "Explorer"));
        panel.select_source(Source::Steve);
        let uuid = panel.save(&dir).unwrap();
        assert_eq!(uuid, "offline-a");
        let config = offline_skin::load(&dir, "offline-a").unwrap();
        assert_eq!(config.source, Source::Steve);
        assert_eq!(config.variant, Variant::Classic);
        let saved = offline_skin::load_png(&dir, "offline-a").unwrap();
        assert_eq!(saved, offline_skin::builtin_skin(Source::Steve, 0).unwrap().0);
        assert!(panel.saved_config.is_some());
        assert_eq!(panel.preview_png.as_deref(), Some(saved.as_slice()));

        panel.select_source(Source::Alex);
        panel.save(&dir).unwrap();
        let config = offline_skin::load(&dir, "offline-a").unwrap();
        assert_eq!(config.source, Source::Alex);
        assert_eq!(config.variant, Variant::Slim);
        let saved = offline_skin::load_png(&dir, "offline-a").unwrap();
        assert_eq!(saved, offline_skin::builtin_skin(Source::Alex, 0).unwrap().0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn random_lands_on_one_of_the_eighteen_and_is_fixed_after_saving() {
        let dir = temp_dir("random");
        let mut panel = Panel::new();
        panel.sync(&dir, target("offline-b", "Explorer"));
        panel.select_source(Source::Random);
        panel.refresh(&dir);
        panel.save(&dir).unwrap();
        let config = offline_skin::load(&dir, "offline-b").unwrap();
        assert_eq!(config.source, Source::Random);
        let saved = offline_skin::load_png(&dir, "offline-b").unwrap();
        let hit = aicraft_core::skin::DEFAULT_SKINS
            .iter()
            .find(|skin| skin.png == saved.as_slice())
            .expect("随机皮肤应来自内置的 18 张");
        assert_eq!(
            config.variant,
            if hit.slim { Variant::Slim } else { Variant::Classic }
        );
        // 重新打开：随机种子从落盘的那张反推，预览与再保存都还是同一张。
        let mut again = Panel::new();
        again.sync(&dir, target("offline-b", "Explorer"));
        assert!(again.saved_config.is_some());
        assert_eq!(again.preview_png.as_deref(), Some(saved.as_slice()));
        again.save(&dir).unwrap();
        assert_eq!(offline_skin::load_png(&dir, "offline-b").unwrap(), saved);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn switching_the_target_reloads_from_disk_and_an_unconfigured_one_starts_clean() {
        let dir = temp_dir("reload");
        let mut panel = Panel::new();
        panel.sync(&dir, target("offline-a", "Alpha"));
        assert!(panel.saved_config.is_none());
        assert!(panel.preview_png.is_some(), "未配置时预览一张随机内置皮肤");
        panel.select_source(Source::Steve);
        panel.save(&dir).unwrap();

        panel.sync(&dir, target("offline-b", "Beta"));
        assert!(panel.saved_config.is_none());
        assert_eq!(panel.source, Source::Random);
        // 未保存时的随机预览就是保存会落盘的那一张。
        assert_eq!(
            panel.preview_png.as_deref(),
            offline_skin::builtin_skin(Source::Random, panel.random_seed).map(|(png, _)| png)
        );
        panel.save(&dir).unwrap();
        assert!(offline_skin::load(&dir, "offline-a").is_some());
        assert_eq!(offline_skin::load(&dir, "offline-b").unwrap().source, Source::Random);

        panel.sync(&dir, target("offline-a", "Alpha"));
        assert_eq!(panel.source, Source::Steve);
        assert!(panel.saved_config.is_some());
        assert_eq!(
            panel.preview_png.as_deref(),
            offline_skin::load_png(&dir, "offline-a").as_deref()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_corrupted_or_missing_saved_skin_falls_back_without_panicking() {
        let dir = temp_dir("corrupt");
        let folder = offline_skin::dir_for(&dir, "offline-c");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("config.json"), "{broken").unwrap();
        let mut panel = Panel::new();
        panel.sync(&dir, target("offline-c", "Gamma"));
        assert!(panel.saved_config.is_none());
        assert_eq!(panel.source, Source::Random);
        assert!(panel.preview_png.is_some());

        // 配置在、贴图丢了：当作没保存，并给出提示。
        std::fs::write(folder.join("config.json"), "{\"source\":\"steve\",\"variant\":\"classic\"}").unwrap();
        let mut panel = Panel::new();
        panel.sync(&dir, target("offline-c", "Gamma"));
        assert!(panel.saved_config.is_none());
        assert!(
            panel
                .error
                .as_deref()
                .unwrap_or("")
                .contains("丢失")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_custom_picture_is_validated_and_keeps_its_model() {
        let dir = temp_dir("custom");
        let file = dir.join("my skin.png");
        let png = skin_png(64, 64);
        std::fs::write(&file, &png).unwrap();
        let mut panel = Panel::new();
        panel.sync(&dir, target("offline-d", "Delta"));
        panel.select_source(Source::Custom);
        assert!(panel.save(&dir).is_err(), "还没选图片不能保存");
        panel.set_custom(&file, png.clone());
        assert_eq!(panel.source, Source::Custom);
        assert!(panel.error.is_none());
        panel.set_custom_variant(Variant::Slim);
        panel.save(&dir).unwrap();
        let config = offline_skin::load(&dir, "offline-d").unwrap();
        assert_eq!(config.source, Source::Custom);
        assert_eq!(config.variant, Variant::Slim);
        assert_eq!(offline_skin::load_png(&dir, "offline-d").unwrap(), png);

        // 64×32 只收经典模型。
        let mut panel = Panel::new();
        panel.sync(&dir, target("offline-e", "Echo"));
        panel.set_custom(&file, skin_png(64, 32));
        panel.set_custom_variant(Variant::Slim);
        assert!(panel.error.as_deref().unwrap_or("").contains("经典"));
        panel.save(&dir).unwrap();
        assert_eq!(offline_skin::load(&dir, "offline-e").unwrap().variant, Variant::Classic);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_invalid_custom_picture_keeps_the_previous_selection() {
        let dir = temp_dir("badpic");
        let file = dir.join("bad.png");
        std::fs::write(&file, b"not a png").unwrap();
        let mut panel = Panel::new();
        panel.sync(&dir, target("offline-f", "Foxtrot"));
        let before = panel.preview_png.clone();
        panel.set_custom(&file, b"not a png".to_vec());
        assert!(panel.error.is_some());
        assert!(panel.saved_config.is_none());
        assert!(panel.custom_png.is_none());
        assert_eq!(panel.preview_png, before, "坏图不该顶掉原来的预览");
        // 尺寸不对（32×32）同样拒收。
        let wrong = dir.join("32.png");
        std::fs::write(&wrong, skin_png(32, 32)).unwrap();
        panel.set_custom(&wrong, skin_png(32, 32));
        assert!(panel.error.as_deref().unwrap_or("").contains("64×64"));
        assert!(panel.custom_png.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn official_needs_a_fresh_result_for_the_typed_name() {
        let dir = temp_dir("official");
        let mut panel = Panel::new();
        panel.sync(&dir, target("offline-g", "Golf"));
        panel.select_source(Source::Official);
        panel.set_official_name("TKZC208".to_string());
        assert!(panel.save(&dir).is_err(), "没刷新过不能保存正版皮肤");
        assert!(!offline_skin::dir_for(&dir, "offline-g").exists());

        let seq = panel.official_seq();
        let skin = OfficialSkin {
            id: "0123456789abcdef0123456789abcdef".to_string(),
            name: "TKZC208".to_string(),
            png: skin_png(64, 64),
            variant: Variant::Slim,
        };
        panel.apply_official(seq, Ok(skin.clone()));
        assert_eq!(panel.official_name, "TKZC208");
        assert_eq!(panel.preview_png.as_deref(), Some(skin.png.as_slice()));
        let uuid = panel.save(&dir).unwrap();
        assert_eq!(uuid, "offline-g");
        let config = offline_skin::load(&dir, "offline-g").unwrap();
        assert_eq!(config.source, Source::Official);
        assert_eq!(config.official_name, "TKZC208");
        assert_eq!(config.variant, Variant::Slim);
        assert_eq!(offline_skin::load_png(&dir, "offline-g").unwrap(), skin.png);

        // 改了名字，之前的结果作废，得重新刷新。
        panel.set_official_name("SomeoneElse".to_string());
        assert!(panel.official.is_none());
        assert!(panel.save(&dir).is_err());
        assert_eq!(offline_skin::load(&dir, "offline-g").unwrap().official_name, "TKZC208");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_lookup_leaves_a_message_and_stale_fetches_are_dropped() {
        let dir = temp_dir("failed");
        let mut panel = Panel::new();
        panel.sync(&dir, target("offline-h", "Hotel"));
        panel.select_source(Source::Official);
        panel.set_official_name("NoSuchPlayer".to_string());
        let seq = panel.official_seq();
        panel.apply_official(seq, Err("未找到名为「NoSuchPlayer」的正版玩家。".to_string()));
        assert!(panel.error.as_deref().unwrap_or("").contains("未找到"));
        assert!(panel.official.is_none());
        assert!(panel.save(&dir).is_err());

        // 换账户后，旧序号的结果不落到新账户上。
        let stale = panel.official_seq();
        panel.sync(&dir, target("offline-i", "India"));
        let skin = OfficialSkin {
            id: String::new(),
            name: "NoSuchPlayer".to_string(),
            png: skin_png(64, 64),
            variant: Variant::Classic,
        };
        panel.apply_official(stale, Ok(skin));
        assert!(panel.official.is_none());
        assert!(panel.error.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn poll_collects_an_official_result_and_notices_a_hangup() {
        let ctx = egui::Context::default();
        let mut panel = Panel::new();
        let (tx, rx) = std::sync::mpsc::channel();
        let seq = panel.official_seq();
        panel.official_rx = Some((seq, rx));
        panel.source = Source::Official;
        panel.set_official_name("TKZC208".to_string());
        let skin = OfficialSkin {
            id: String::new(),
            name: "TKZC208".to_string(),
            png: skin_png(64, 64),
            variant: Variant::Classic,
        };
        tx.send(Ok(skin)).unwrap();
        panel.poll(&ctx);
        assert!(!panel.is_fetching());
        assert_eq!(panel.official.as_ref().map(|s| s.name.as_str()), Some("TKZC208"));
        assert!(panel.notice.as_deref().unwrap_or("").contains("保存皮肤"));

        let (tx, rx) = std::sync::mpsc::channel::<Result<OfficialSkin, String>>();
        drop(tx);
        panel.official_rx = Some((panel.official_seq(), rx));
        panel.poll(&ctx);
        assert!(!panel.is_fetching());
        assert!(panel.error.as_deref().unwrap_or("").contains("中断"));
        let _ = std::fs::remove_dir_all(temp_dir("poll"));
    }

    #[test]
    fn a_failed_write_leaves_saved_state_and_preview_alone() {
        let root = temp_dir("writefail");
        // accounts_dir 是个普通文件：建不出 offline-skins 目录，写盘必然失败。
        let blocked = root.join("not-a-dir");
        std::fs::write(&blocked, b"x").unwrap();
        let mut panel = Panel::new();
        panel.sync(&blocked, target("offline-j", "Juliet"));
        panel.select_source(Source::Steve);
        let preview_before = panel.preview_png.clone();
        assert!(panel.preview_png.is_some());
        let err = panel.save(&blocked).unwrap_err();
        assert!(!err.is_empty());
        assert!(panel.saved_config.is_none(), "写盘失败不能留下已保存状态");
        assert!(panel.error.is_some());
        assert!(panel.notice.is_none());
        assert_eq!(panel.preview_png, preview_before);
        assert!(panel.dirty);

        // 已有保存记录时：再次写盘失败，旧的已保存版本原封不动。
        let dir = temp_dir("writefail2");
        let mut panel = Panel::new();
        panel.sync(&dir, target("offline-k", "Kilo"));
        panel.select_source(Source::Steve);
        panel.save(&dir).unwrap();
        let saved_before = panel.saved_config.clone().unwrap();
        let file = dir.join("a.png");
        std::fs::write(&file, skin_png(64, 64)).unwrap();
        // 删掉整个 offline-skins 目录再把它占成一个文件，模拟写盘环境坏掉。
        std::fs::remove_dir_all(offline_skin::root_dir(&dir)).unwrap();
        std::fs::write(offline_skin::root_dir(&dir), b"x").unwrap();
        panel.set_custom(&file, skin_png(64, 64));
        assert!(panel.save(&dir).is_err());
        
        assert_eq!(panel.saved_config.as_ref(), Some(&saved_before));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn forgetting_the_deleted_account_clears_the_draft() {
        let dir = temp_dir("forget");
        let mut panel = Panel::new();
        panel.sync(&dir, target("offline-l", "Lima"));
        panel.select_source(Source::Alex);
        panel.save(&dir).unwrap();
        panel.forget("someone-else");
        assert_eq!(panel.uuid.as_deref(), Some("offline-l"));
        panel.forget("offline-l");
        assert_eq!(panel.uuid.as_deref(), None);
        assert!(panel.saved_config.is_none());
        // 真实流程里 `remove_account` 先删账号再 `purge` 磁盘数据，再回到面板。
        offline_skin::purge(&dir, "offline-l").unwrap();
        panel.sync(&dir, target("offline-l", "Lima"));
        assert!(panel.saved_config.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refresh_behaviour_matches_the_selected_source() {
        let dir = temp_dir("refresh");
        let mut panel = Panel::new();
        panel.sync(&dir, target("offline-m", "Mike"));
        panel.select_source(Source::Steve);
        panel.refresh(&dir);
        assert!(panel.notice.as_deref().unwrap_or("").contains("无需刷新"));
        panel.select_source(Source::Random);
        panel.refresh(&dir);
        assert!(panel.notice.as_deref().unwrap_or("").contains("随机"));
        assert!(panel.dirty);
        panel.select_source(Source::Official);
        panel.set_official_name("ab".to_string());
        panel.refresh(&dir);
        assert!(panel.error.is_some());
        assert!(!panel.is_fetching());
        panel.set_official_name(String::new());
        panel.refresh(&dir);
        assert!(panel.error.as_deref().unwrap_or("").contains("输入正版玩家名"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 把一帧里画出来的文字按顺序拼起来，供渲染测试核对面板内容。
    fn collect_text(shape: &egui::epaint::Shape, out: &mut String) {
        match shape {
            egui::epaint::Shape::Text(text) => out.push_str(text.galley.text()),
            egui::epaint::Shape::Vec(items) => {
                for item in items {
                    collect_text(item, out);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn the_inline_panel_shows_a_saved_account_inside_the_host_ui() {
        let dir = temp_dir("inline");
        let uuid = "offline-inline";
        let mut saved = Panel::new();
        saved.sync(&dir, target(uuid, "Indigo"));
        saved.select_source(Source::Alex);
        saved.save(&dir).unwrap();

        // 卡片下拉用的内嵌面板：不套外层卡片，按已保存账户的 uuid 与名字从磁盘回填。
        let mut inline = Panel::new();
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        let mut outcome = None;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 900.0),
                )),
                ..Default::default()
            },
            |ui| {
                ui.set_width(920.0);
                outcome = inline.ui_inline(ui, &ctx, &dir, uuid, "Indigo");
            },
        );
        out.textures_delta.clear();
        assert!(outcome.is_none(), "只是画一帧，不该有选图或保存结果");
        assert_eq!(inline.uuid.as_deref(), Some(uuid));
        assert_eq!(
            inline.saved_config.as_ref().map(|c| c.source),
            Some(Source::Alex)
        );
        assert_eq!(inline.name, "Indigo");
        assert!(!inline.dirty);
        assert!(inline.preview_tex.is_some(), "预览贴图应已按草稿生成");

        let mut text = String::new();
        for clipped in &out.shapes {
            collect_text(&clipped.shape, &mut text);
        }
        for expected in [
            "离线皮肤",
            "已保存：Alex · 纤细模型",
            "离线皮肤仅自己可见，支持 1.16+ 版本；其余版本仍显示原版默认皮肤。",
            "应用于离线玩家名「Indigo」",
            "随机",
            "Steve",
            "正版皮肤",
            "自定义",
            "保存皮肤",
            "刷新",
        ] {
            assert!(
                text.contains(expected),
                "内嵌面板缺少「{}」：{}",
                expected,
                text
            );
        }
        // 目标恒是已保存账户：不再出现草稿占位，也不再逐段列版本或旧的「26.x」。
        assert!(
            !text.contains("在上方输入离线玩家名后"),
            "内嵌面板不该有草稿占位：{}",
            text
        );
        for old in ["1.21.8", "1.21.9", "26.2", "26.3", "26.x"] {
            assert!(!text.contains(old), "内嵌面板不应再出现 {}：{}", old, text);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_card_panel_and_the_draft_page_panel_keep_their_own_state() {
        let dir = temp_dir("two-panels");
        let uuid = "offline-card";
        let mut page = Panel::new();
        page.sync(&dir, target("offline-draft", "Draft"));
        page.select_source(Source::Steve);
        let mut card = Panel::new();
        card.sync(&dir, target(uuid, "Card"));
        card.select_source(Source::Alex);
        assert!(page.dirty && card.dirty);

        // 卡片面板忘掉自己的目标（账号被删），「离线账户」页还没保存的草稿原样留着。
        card.forget(uuid);
        assert_eq!(card.uuid.as_deref(), None);
        assert!(card.saved_config.is_none());
        assert_eq!(page.uuid.as_deref(), Some("offline-draft"));
        assert_eq!(page.source, Source::Steve);
        assert!(page.dirty, "另一块面板的草稿不该被清掉");

        // 切到别的卡片只重填卡片面板；草稿页的实例不动。
        card.sync(&dir, target("offline-other", "Other"));
        assert_eq!(card.name, "Other");
        assert_eq!(page.name, "Draft");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_saved_custom_skin_does_not_claim_no_picture_was_chosen() {
        let dir = temp_dir("custom-label");
        let uuid = "offline-custom";
        let file = dir.join("moss.png");
        let png = skin_png(64, 64);
        std::fs::write(&file, &png).unwrap();

        // 刚挑了新文件：旁边写文件名。
        let mut panel = Panel::new();
        panel.sync(&dir, target(uuid, "Juniper"));
        panel.set_custom(&file, png);
        assert_eq!(
            custom_pick_label(panel.custom_path.as_deref(), panel.custom_png.is_some()),
            "已选：moss.png"
        );
        panel.save(&dir).unwrap();

        // 重新打开（卡片内嵌回填也一样）：只有已保存的图片，没有新路径。
        let mut back = Panel::new();
        back.sync(&dir, target(uuid, "Juniper"));
        assert_eq!(back.source, Source::Custom);
        assert!(back.custom_path.is_none(), "从磁盘回填没有新路径");
        assert!(back.custom_png.is_some(), "从磁盘回填有已保存的图片");
        let label = custom_pick_label(back.custom_path.as_deref(), back.custom_png.is_some());
        assert_eq!(label, "正在使用已保存的图片");
        assert!(!label.contains("尚未选择"));
        // 两者都没有时才说尚未选择。
        assert_eq!(custom_pick_label(None, false), "尚未选择 PNG 图片");

        // 真画一帧内嵌面板：标签与右上角状态、预览一致，不再自相矛盾。
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 900.0),
                )),
                ..Default::default()
            },
            |ui| {
                ui.set_width(920.0);
                let _ = back.ui_inline(ui, &ctx, &dir, uuid, "Juniper");
            },
        );
        out.textures_delta.clear();
        let mut text = String::new();
        for clipped in &out.shapes {
            collect_text(&clipped.shape, &mut text);
        }
        for expected in [
            "已保存：自定义 · 经典模型",
            "正在使用已保存的图片",
            "选择图片…",
        ] {
            assert!(
                text.contains(expected),
                "内嵌面板缺少「{}」：{}",
                expected,
                text
            );
        }
        assert!(
            !text.contains("尚未选择 PNG 图片"),
            "已保存的自定义皮肤不该再说尚未选择：{}",
            text
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
