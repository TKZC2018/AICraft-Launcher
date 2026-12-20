//! 账户页里那张能展开的卡片：皮肤预览、换皮肤、换披风。
//!
//! 联网的部分都在这里，但一次只跑一件事：读档案、传皮肤、换披风都是
//! 几秒级的事，排队比并发好解释 —— 卡片上只转一个圈，不会同时转三个。
//!
//! 两处刻意的取舍：
//!
//! - 只服务正版账号。皮肤站（authlib-injector 那一系）用的是另一套端点，
//!   字段名和权限判定都不同，猜错一次就会把别人的皮肤站写坏。遇到这类
//!   账号，卡片里只留一句话，不摆按钮。
//! - 披风只能从已拥有的里挑。官方接口不接受上传披风图，所以这里列的是
//!   账号身上那几件，点一下就换。

use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc::{self, Receiver};

use egui::{Sense, Vec2};

use aicraft_core::auth::store::StoredAccount;
use aicraft_core::skinlib::Library;
use aicraft_core::skinservice::{self, Cape, Variant, Wardrobe};

use crate::theme;

/// 一张展开的卡片要做的事。闭包里改不了 App，所以先记下来。
#[derive(PartialEq, Eq, Debug)]
pub enum Action {
    /// 切换成这个账号（进游戏就用它）
    Use,
    /// 展开 / 收起这一张
    Toggle,
    /// 续一次期
    Refresh,
    /// 从本机删掉这个账号
    Remove,
    /// 挑一张本地皮肤图（挑完由外面接着调 upload）
    Pick,
    /// 把皮肤恢复成原版默认那张
    ResetSkin,
    /// 上一次读档案失败了，再读一遍（只重读，不碰令牌）。
    Retry,
    /// 令牌过期了：先续一次期，再拿新令牌把档案重读一遍。
    /// 光把同一份旧令牌再送一遍，只会撞同一堵墙。
    RenewAndLoad,
    /// 换披风；空串表示摘掉
    Cape(String),
    /// 把身上这张皮肤连同当前模型存进本地皮肤库
    SaveTemplate,
    /// 换上皮肤库里的某一条（读图 → 上传）
    ApplyTemplate(String),
    /// 从皮肤库里删掉某一条
    RemoveTemplate(String),
    /// 给编辑中的那条换一张贴图（挑完由外面接着调 set_edit_png）
    PickEditImage,
    /// 离线账户卡片的展开区里，内嵌皮肤面板这一帧的结果（选图 / 保存成功）
    OfflineSkin(crate::offline_skin_ui::Outcome),
}

/// 这个账号为什么不能在这里改材质；能改就是 None。
///
/// 两种都拦下来：离线名字背后压根没有服务器；皮肤站的端点又是另一套。
/// 界面上把按钮收掉，比按下去再弹一句「服务器拒绝了」体面得多。
pub fn not_editable(account: &StoredAccount) -> Option<&'static str> {
    if account.offline {
        return Some("离线账户的皮肤请在「离线账户」页的离线皮肤面板设置。");
    }
    if !skinservice::supports(account.api_root.as_deref()) {
        return Some("皮肤站账号的材质需在皮肤站网站修改，这里无法代办。");
    }
    None
}

/// 一次请求拿回来的东西：档案 + 那张皮肤的原图。
struct Snapshot {
    wardrobe: Wardrobe,
    /// (宽, 高, RGBA)。取不到就留空，卡片上画个占位。
    skin: Option<(usize, usize, Vec<u8>)>,
    /// 同一张图的原始 PNG 字节。
    ///
    /// 存进皮肤库、再上传回去，都要的是这一份原件 —— 拿解码后的像素重新编码
    /// 一遍，等于替玩家的图重做一次压缩，没必要。
    raw: Option<Vec<u8>>,
    /// 每一件披风的缩略图，连同它的名字与是否穿着。
    ///
    /// 一起在后台拉完：一张披风图只有几 KB，八件也就是几次往返。
    /// 分成「先列名字、点开才加载图」的话，玩家点了才看见一片灰框，
    /// 还不如展开时多等半秒。
    capes: Vec<CapeArt>,
}

/// 一件披风：名字、是否穿着、以及裁好的缩略图。
///
/// 缩略图是裁过的：披风贴图四周大半是透明，留着会让图案缩成一粒米。
pub struct CapeArt {
    pub id: String,
    pub label: String,
    pub active: bool,
    /// (宽, 高, RGBA)；图没取到就是 None，界面上退成一个色块。
    pixels: Option<(usize, usize, Vec<u8>)>,
}

impl CapeArt {
    /// 宽高比。披风是「一块长方形的布」，缩略图得按这个比例裁，
    /// 硬塞进正方形会把整块布压扁成一格色块。
    pub fn aspect(&self) -> f32 {
        match self.pixels.as_ref() {
            Some((width, height, _)) if *height > 0 => *width as f32 / *height as f32,
            _ => 1.0,
        }
    }
}

enum Reply {
    Loaded(Result<Snapshot, String>),
    Changed(Result<Snapshot, String>),
}

/// 一个账号的衣柜。
pub struct Room {
    /// 请求在飞
    pub loading: bool,
    /// 账号现在穿着什么
    pub wardrobe: Option<Wardrobe>,
    /// 上一次读取失败的原因
    pub error: Option<String>,
    /// 这次失败是不是「令牌过期」。是的话，能修它的那颗按钮是续期，
    /// 不是把同一份旧令牌再送一遍。
    pub expired: bool,
    /// 一句提示：(话, 是不是坏消息)
    pub note: Option<(String, bool)>,
    /// 这张卡片是不是展开着
    pub expanded: bool,
    /// 上传皮肤时选的模型
    pub variant: Variant,
    skin: Option<(usize, usize, Vec<u8>)>,
    /// 身上这张皮肤的原始 PNG；存进皮肤库要用它。
    raw: Option<Vec<u8>>,
    /// 由 skin 生成的纹理；换皮肤后置空让它重建
    tex: Option<egui::TextureHandle>,
    capes: Vec<CapeArt>,
    /// 披风 id → 缩略图纹理。换过披风就整张清掉重烤。
    cape_tex: HashMap<String, egui::TextureHandle>,
}

impl Room {
    /// 身上这张皮肤的贴图拿到了没有（存库要用它）。
    pub fn has_skin(&self) -> bool {
        self.raw.is_some()
    }
}

impl Default for Room {
    fn default() -> Room {
        Room {
            loading: false,
            wardrobe: None,
            error: None,
            expired: false,
            note: None,
            expanded: false,
            variant: Variant::Classic,
            skin: None,
            raw: None,
            tex: None,
            capes: Vec::new(),
            cape_tex: HashMap::new(),
        }
    }
}

impl Room {
    fn put(&mut self, snapshot: Snapshot) {
        self.loading = false;
        self.error = None;
        self.expired = false;
        self.skin = snapshot.skin;
        self.raw = snapshot.raw;
        // 单选框跟着身上这张皮肤走：换完手一抖点了别的模型，
        // 再上传出去就不是原来那个人了。读回来先对齐一次。
        if let Some(worn) = snapshot.wardrobe.active_skin().and_then(|skin| skin.variant) {
            self.variant = worn;
        }
        self.wardrobe = Some(snapshot.wardrobe);
        self.capes = snapshot.capes;
        // 换了皮肤就要重画：纹理是照着上一张图烤出来的
        self.tex = None;
        self.cape_tex.clear();
    }

    fn fail(&mut self, message: String) {
        self.loading = false;
        // 「登录已过期」这句是 core 写死的文案（`skinservice.rs` 的 `401 => Err(...)`）。
        // 在出错的地方就记下这是哪一类，比在界面层再比一遍字符串可靠。
        self.expired = message.contains("过期");
        self.error = Some(message);
        self.raw = None;
        self.tex = None;
        self.cape_tex.clear();
    }
}

#[derive(Default)]
pub struct State {
    rooms: HashMap<String, Room>,
    /// 现在展开着哪个账号
    pub active: Option<String>,
    rx: Option<Receiver<(String, Reply)>>,
    /// 本地皮肤库：一个账号一个。第一次用到时才去读盘，没打开过账户页就不碰磁盘。
    libraries: HashMap<String, Library>,
    /// 皮肤库缩略图：账号 → （模板 id → 纹理）。存/删之后把那个账号的整张清掉重烤。
    lib_tex: HashMap<String, HashMap<String, egui::TextureHandle>>,
    /// 正在编辑的那一条模板。
    editing: Option<Editor>,

}

/// 正在编辑的模板：名字、模型、要不要换一张贴图，都先放在这儿。
///
/// 改完之前一个字节都不落盘：玩家点「取消」，库里还是原来那条。
pub struct Editor {
    /// 哪张卡片的库（一人一库）。
    pub uuid: String,
    /// 库里那一条的 id。换过贴图或模型之后它会变。
    pub id: String,
    /// 改到一半的名字。
    name: String,
    /// 改到一半的模型。
    variant: Variant,
    /// 新挑的贴图。空着表示沿用库里那张。
    png: Option<Vec<u8>>,
    /// 新贴图裁出来的那张脸，给编辑行看个对照。
    tex: Option<egui::TextureHandle>,
    /// 名字输入框刚打开、光标还没放进去。
    focus: bool,
}

impl State {
    pub fn new() -> State {
        State::default()
    }


    /// 某个账号的本地皮肤库（第一次调用时读盘）。
    ///
    /// 一人一库：皮肤跟着账号走，两个账号共用一个库会让人分不清「这条是给谁的」。
    /// 第一次打开时顺便看看有没有老版本留下的「共用库」，有就整份收下。
    pub fn library(&mut self, uuid: &str) -> &mut Library {
        // 路径编排（含把老位置的库搬过来）全在 core 里，这里只认账号。
        self.libraries
            .entry(uuid.to_string())
            .or_insert_with(|| aicraft_core::skinlib::open_for(uuid))
    }

    /// 只看不读盘的那一版：这个账号还没打开过库就返回 None，
    /// 别为了画一行字去建目录。
    pub fn library_ref(&self, uuid: &str) -> Option<&Library> {
        self.libraries.get(uuid)
    }

    /// 取（必要时新建）某个账号的衣柜。
    pub fn room(&mut self, uuid: &str) -> &mut Room {
        self.rooms.entry(uuid.to_string()).or_default()
    }

    pub fn room_ref(&self, uuid: &str) -> Option<&Room> {
        self.rooms.get(uuid)
    }

    /// 有没有请求在飞。
    pub fn busy(&self) -> bool {
        self.rx.is_some()
    }

    pub fn is_expanded(&self, uuid: &str) -> bool {
        self.rooms
            .get(uuid)
            .map(|room| room.expanded)
            .unwrap_or(false)
    }

    /// 展开一张卡片；同一时间只展开一张。
    pub fn expand(&mut self, uuid: &str) {
        self.active = Some(uuid.to_string());
        for (key, room) in self.rooms.iter_mut() {
            room.expanded = key == uuid;
        }
        self.rooms.entry(uuid.to_string()).or_default().expanded = true;
    }

    /// 账号被移除：衣柜里的东西一并丢掉，别留着幽灵卡片。
    ///
    /// 磁盘上的库由调用方接着 `skinlib::purge` 删掉；这里只把内存里那份
    /// 松开 —— 目录都删了还攥着 `Library`，下次存图会朝一个不存在的路径写。
    pub fn forget(&mut self, uuid: &str) {
        self.rooms.remove(uuid);
        self.libraries.remove(uuid);
        self.lib_tex.remove(uuid);
        if self.editing.as_ref().map(|e| e.uuid.as_str()) == Some(uuid) {
            self.editing = None;
        }
        if self.active.as_deref() == Some(uuid) {
            self.active = None;
        }
    }

    pub fn collapse(&mut self, uuid: &str) {
        if let Some(room) = self.rooms.get_mut(uuid) {
            room.expanded = false;
        }
        if self.active.as_deref() == Some(uuid) {
            self.active = None;
        }
    }

    /// 卡片刚展开时叫一次：手上还没有档案就去读。
    ///
    /// 读失败过就停在原地等人点「重试」，不然每次重绘都会再敲一遍网络。
    pub fn ensure(&mut self, account: &StoredAccount) {
        if self
            .rooms
            .get(&account.uuid)
            .map(|room| room.expanded && room.error.is_some())
            .unwrap_or(false)
        {
            return;
        }
        if let Some(reason) = not_editable(account) {
            // 改不了材质的账号：卡片照常展开，只是不摆按钮。这句不是错误，
            // 所以走 note 而不是 error —— 红字会让人以为出事了。
            let room = self.room(&account.uuid);
            room.note = Some((reason.to_string(), false));
            return;
        }
        let ready = self
            .rooms
            .get(&account.uuid)
            .map(|room| room.wardrobe.is_some() || room.loading || room.error.is_some())
            .unwrap_or(false);
        if ready {
            return;
        }
        self.load(account);
    }

    /// 手动重新读一遍（失败之后按「重试」）。
    pub fn load(&mut self, account: &StoredAccount) {
        if let Some(reason) = not_editable(account) {
            self.room(&account.uuid).note = Some((reason.to_string(), false));
            return;
        }
        let token = account.access_token.clone();
        self.spawn(&account.uuid, false, move || {
            let wardrobe = skinservice::fetch_wardrobe(&aicraft_core::auth::CurlHttp, &token)?;
            Ok(snapshot(wardrobe))
        });
    }

    /// 上传一张皮肤。png 已经是读好的字节。
    pub fn upload(&mut self, account: &StoredAccount, png: Vec<u8>) {
        if !skinservice::supports(account.api_root.as_deref()) {
            return;
        }
        let token = account.access_token.clone();
        let uuid = account.uuid.clone();
        let variant = self.room(&uuid).variant;
        self.room(&uuid).note = None;
        self.spawn(&uuid, true, move || {
            let wardrobe =
                skinservice::upload_skin(&aicraft_core::auth::CurlHttp, &token, &png, variant)?;
            Ok(snapshot(wardrobe))
        });
    }

    /// 把皮肤恢复成原版默认那张。
    pub fn reset_skin(&mut self, account: &StoredAccount) {
        if !skinservice::supports(account.api_root.as_deref()) {
            return;
        }
        let token = account.access_token.clone();
        let uuid = account.uuid.clone();
        self.room(&uuid).note = None;
        self.spawn(&uuid, true, move || {
            let wardrobe = skinservice::reset_skin(&aicraft_core::auth::CurlHttp, &token)?;
            Ok(snapshot(wardrobe))
        });
    }

    /// 换一件披风；cape_id 为空就摘掉。
    pub fn set_cape(&mut self, account: &StoredAccount, cape_id: &str) {
        if !skinservice::supports(account.api_root.as_deref()) {
            return;
        }
        let token = account.access_token.clone();
        let uuid = account.uuid.clone();
        let cape_id = cape_id.to_string();
        self.room(&uuid).note = None;
        self.spawn(&uuid, true, move || {
            let wardrobe = if cape_id.trim().is_empty() {
                skinservice::clear_cape(&aicraft_core::auth::CurlHttp, &token)?
            } else {
                skinservice::set_cape(&aicraft_core::auth::CurlHttp, &token, &cape_id)?
            };
            Ok(snapshot(wardrobe))
        });
    }

    /// 把身上这张皮肤存进本地皮肤库。
    ///
    /// 存的是「贴图 + 现在选的模型」：同一张图配经典手臂和细手臂，在原版眼里
    /// 是两张不同的皮肤，所以模型跟着一起存。名字先沿用「皮肤 N」，玩家想改
    /// 再双击改。
    pub fn save_template(&mut self, account: &StoredAccount) -> Result<String, String> {
        let Some(room) = self.rooms.get(&account.uuid) else {
            return Err("尚未读取到这个账号的皮肤".to_string());
        };
        let Some(bytes) = room.raw.clone() else {
            return Err("当前皮肤的贴图尚未下载完成，请稍后再保存".to_string());
        };
        let variant = room.variant;
        let id = self.library(&account.uuid).save(&bytes, variant, None)?;
        // 新存进来的那条还没有缩略图，清掉让下一帧重烤。
        self.lib_tex.remove(&account.uuid);
        Ok(id)
    }

    /// 换上皮肤库里的某一条：读图 → 按它自己的模型上传。
    ///
    /// 模型取模板自己记的那一个，不取卡片上当前选的 —— 玩家存的时候挑了
    /// 细手臂，就是想让它一直细下去。
    pub fn apply_template(&mut self, account: &StoredAccount, id: &str) {
        if !skinservice::supports(account.api_root.as_deref()) {
            return;
        }
        let Some(template) = self.library(&account.uuid).get(id).cloned() else {
            self.room(&account.uuid).note = Some(("这条模板已不在皮肤库中".to_string(), true));
            return;
        };
        let Some(bytes) = self.library(&account.uuid).read_png(id) else {
            self.room(&account.uuid).note = Some(("这条模板的贴图文件无法读取".to_string(), true));
            return;
        };
        let token = account.access_token.clone();
        let uuid = account.uuid.clone();
        // 单选框跟着走：换完之后卡片上显示的模型要和身上的一致。
        self.room(&uuid).variant = template.variant;
        self.room(&uuid).note = None;
        self.spawn(&uuid, true, move || {
            let wardrobe = skinservice::upload_skin(
                &aicraft_core::auth::CurlHttp,
                &token,
                &bytes,
                template.variant,
            )?;
            Ok(snapshot(wardrobe))
        });
    }

    /// 从某个账号的皮肤库里删掉一条。
    pub fn remove_template(&mut self, uuid: &str, id: &str) -> Result<(), String> {
        self.library(uuid).remove(id)?;
        if let Some(tex) = self.lib_tex.get_mut(uuid) {
            tex.remove(id);
        }
        if let Some(editor) = self.editing.as_ref()
            && editor.uuid == uuid
            && editor.id == id
        {
            self.editing = None;
        }
        Ok(())
    }

    /// 正在编辑的是哪一条：账号、模板 id。
    pub fn editing(&self) -> Option<(&str, &str)> {
        self.editing
            .as_ref()
            .map(|editor| (editor.uuid.as_str(), editor.id.as_str()))
    }

    /// 打开某一条的编辑行：名字、模型都先按库里现有的填好。
    pub fn begin_edit(&mut self, uuid: &str, id: &str) {
        let Some(template) = self.library_ref(uuid).and_then(|lib| lib.get(id)) else {
            return;
        };
        self.editing = Some(Editor {
            uuid: uuid.to_string(),
            id: id.to_string(),
            name: template.name.clone(),
            variant: template.variant,
            png: None,
            tex: None,
            focus: true,
        });
    }

    /// 编辑行绑定的那一份草稿。
    pub fn editor(&mut self) -> Option<&mut Editor> {
        self.editing.as_mut()
    }

    /// 名字输入框是不是刚打开、该把光标放进去了。
    pub fn take_edit_focus(&mut self) -> bool {
        self.editing
            .as_mut()
            .map(|editor| std::mem::take(&mut editor.focus))
            .unwrap_or(false)
    }

    /// 给编辑中的那一条换一张贴图。
    ///
    /// 尺寸先过一遍官方那套检查：库里每一条将来都要能原样传上去，与其等到
    /// 点「换上」才被服务端拒掉，不如现在就说。
    pub fn set_edit_png(&mut self, ctx: &egui::Context, png: Vec<u8>) -> Result<(), String> {
        aicraft_core::skinservice::check_skin_png(&png)?;
        let Some(editor) = self.editing.as_mut() else {
            return Ok(());
        };
        let name = format!("aicraft-edit-{}-{}", editor.uuid, editor.id);
        editor.tex = skin_face_texture(ctx, &png, &name);
        editor.png = Some(png);
        Ok(())
    }

    /// 不改了，库里那条原样留着。
    pub fn cancel_edit(&mut self) {
        self.editing = None;
    }

    /// 改完了：贴图、模型、名字一起写回去。返回库里那一条的 id。
    ///
    /// 只改了名字时不碰贴图（读盘、重写都省了）；换了贴图或模型，id 会跟着
    /// 变，所以要把缩略图缓存清掉，让下一帧按新 id 重烤。
    pub fn commit_edit(&mut self) -> Result<String, String> {
        let Some(editor) = self.editing.take() else {
            return Ok(String::new());
        };
        let name = aicraft_core::skinlib::clean_name(&editor.name);
        let name = if name.is_empty() {
            None
        } else {
            Some(name)
        };
        match editor.png {
            Some(png) => {
                let id = self
                    .library(&editor.uuid)
                    .replace(&editor.id, &png, editor.variant, name.as_deref())?;
                self.lib_tex.remove(&editor.uuid);
                Ok(id)
            }
            None => {
                // 只改了名字和模型。模型变了 id 也要变，得走 replace 拿新 id。
                let old = self
                    .library_ref(&editor.uuid)
                    .and_then(|lib| lib.get(&editor.id))
                    .cloned()
                    .ok_or_else(|| "这条模板已不在皮肤库中".to_string())?;
                if old.variant == editor.variant {
                    if let Some(name) = name {
                        self.library(&editor.uuid).rename(&editor.id, &name)?;
                    }
                    return Ok(editor.id);
                }
                let png = self
                    .library_ref(&editor.uuid)
                    .and_then(|lib| lib.read_png(&editor.id))
                    .ok_or_else(|| "这条模板的贴图文件无法读取".to_string())?;
                let id = self.library(&editor.uuid).replace(
                    &editor.id,
                    &png,
                    editor.variant,
                    name.as_deref(),
                )?;
                self.lib_tex.remove(&editor.uuid);
                Ok(id)
            }
        }
    }

    /// 收结果。返回的 UUID 表示这个账号换了皮肤，外面要清掉旧头像。
    pub fn poll(&mut self, ctx: &egui::Context) -> Option<String> {
        let rx = self.rx.take()?;
        let mut changed = None;
        loop {
            match rx.try_recv() {
                Ok((uuid, reply)) => {
                    let room = self.rooms.entry(uuid.clone()).or_default();
                    match reply {
                        Reply::Loaded(Ok(snapshot)) => room.put(snapshot),
                        Reply::Loaded(Err(message)) => room.fail(message),
                        Reply::Changed(Ok(snapshot)) => {
                            room.put(snapshot);
                            room.note = Some(("更换完成，进入游戏即可看到。".to_string(), false));
                            changed = Some(uuid.clone());
                        }
                        Reply::Changed(Err(message)) => {
                            room.loading = false;
                            room.note = Some((message, true));
                        }
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    self.rx = Some(rx);
                    ctx.request_repaint_after(std::time::Duration::from_millis(120));
                    return changed;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
            }
        }
        changed
    }

    fn spawn<F>(&mut self, uuid: &str, changed: bool, job: F)
    where
        F: FnOnce() -> Result<Snapshot, String> + Send + 'static,
    {
        if self.rx.is_some() {
            // 上一件事还没回来：这一件先不受理，卡片上仍然只转一个圈。
            self.room(uuid).note = Some(("上一个操作尚未完成，请稍候。".to_string(), true));
            return;
        }
        self.room(uuid).loading = true;
        self.room(uuid).error = None;
        // 新一轮开始了，上一轮那个「过期」的结论也跟着作废。
        self.room(uuid).expired = false;
        let key = uuid.to_string();
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        std::thread::spawn(move || {
            let reply = if changed {
                Reply::Changed(job())
            } else {
                Reply::Loaded(job())
            };
            let _ = tx.send((key, reply));
        });
    }

    /// 这张皮整图的宽高比。没有图就是 1.0（正方形）。
    pub fn skin_aspect(&self, uuid: &str) -> f32 {
        match self.rooms.get(uuid).and_then(|room| room.skin.as_ref()) {
            Some((width, height, _)) if *height > 0 => *width as f32 / *height as f32,
            _ => 1.0,
        }
    }

    /// 皮肤原图烤成纹理（卡片左侧那张大预览）。
    pub fn texture(&mut self, ctx: &egui::Context, uuid: &str) -> Option<egui::TextureId> {
        let room = self.rooms.get_mut(uuid)?;
        if room.tex.is_none() {
            let (width, height, rgba) = room.skin.as_ref()?;
            if *width == 0 || *height == 0 || rgba.len() < width * height * 4 {
                return None;
            }
            let image = egui::ColorImage::from_rgba_unmultiplied([*width, *height], rgba);
            let name = format!("aicraft-wardrobe-{uuid}");
            room.tex = Some(ctx.load_texture(name, image, egui::TextureOptions::NEAREST));
        }
        room.tex.as_ref().map(|tex| tex.id())
    }

    /// 某个账号皮肤库里每一条的缩略图，按模板 id 交出去。
    ///
    /// 只在卡片展开时叫：库里有十几条也就十几张小纹理，一次全烤比
    /// 「滚到哪张烤哪张」简单，而且滚动时不会一格一格地闪。
    pub fn lib_textures(
        &mut self,
        ctx: &egui::Context,
        uuid: &str,
    ) -> HashMap<String, egui::TextureId> {
        // 先把「有哪些条、贴图长什么样」一次问清楚，再动纹理缓存：
        // 两处都挂在 self 上，一边借一边改过不了编译器。
        let library = self.library(uuid);
        let ids: Vec<String> = library.items().iter().map(|i| i.id.clone()).collect();
        let pngs: Vec<(String, Option<Vec<u8>>)> = ids
            .iter()
            .map(|id| (id.clone(), library.read_png(id)))
            .collect();
        let cache = self.lib_tex.entry(uuid.to_string()).or_default();
        if cache.len() != pngs.len() {
            let mut fresh = HashMap::new();
            for (id, bytes) in pngs {
                if let Some(tex) = cache.remove(&id) {
                    fresh.insert(id, tex);
                    continue;
                }
                let Some(bytes) = bytes else {
                    continue;
                };
                // 格子里放的是裁出来的那张脸，不是整张展开图 ——
                // 64×64 的贴图缩到 44 像素，五官全糊成一团色块。
                let Some(texture) = skin_face_texture(
                    ctx,
                    &bytes,
                    &format!("aicraft-skinlib-{uuid}-{id}"),
                ) else {
                    continue;
                };
                fresh.insert(id, texture);
            }
            *cache = fresh;
        }
        cache
            .iter()
            .map(|(id, tex)| (id.clone(), tex.id()))
            .collect()
    }

    /// 把每件披风的缩略图都烤成纹理，按 id 交出去。
    ///
    /// 一次全烤：一张披风图几 KB，八件也只是八张小纹理。缺图的那几件直接
    /// 不进表，界面上按「没有图」退成色块，不会留一格空白。
    pub fn cape_textures(
        &mut self,
        ctx: &egui::Context,
        uuid: &str,
    ) -> HashMap<String, egui::TextureId> {
        let Some(room) = self.rooms.get_mut(uuid) else {
            return HashMap::new();
        };
        if room.cape_tex.is_empty() {
            for art in room.capes.iter() {
                let Some((width, height, rgba)) = art.pixels.as_ref() else {
                    continue;
                };
                if *width == 0 || *height == 0 || rgba.len() < width * height * 4 {
                    continue;
                }
                let image = egui::ColorImage::from_rgba_unmultiplied([*width, *height], rgba);
                let name = format!("aicraft-cape-{uuid}-{}", art.id);
                let texture = ctx.load_texture(name, image, egui::TextureOptions::NEAREST);
                room.cape_tex.insert(art.id.clone(), texture);
            }
        }
        room.cape_tex
            .iter()
            .map(|(id, tex)| (id.clone(), tex.id()))
            .collect()
    }
}

/// 官方档案接口会在披风的 `alias` 里回一个英文名。这里把常见的披风对到
/// 玩家看得懂的中文名：左边是 Wiki 给出的接口别名，右边是预览格子里显示的名字。
/// 查表前两边都会先过一遍 `normalize_cape_alias`，所以大小写、空格、连字符、
/// 撇号上的写法差异不用在表里重复列。
///
/// **译名口径**：中文名取用户指定的中文 Minecraft Wiki（zh.minecraft.wiki）
/// `披风` 页面 zh-cn 版本的译名（`https://zh.minecraft.wiki/w/披风?variant=zh-cn`）：
/// 以主页面所列各披风的中文名为准，接口别名取自各披风条目 Infobox 的 `api`
/// 字段（如 `Minecon2012`、`Founder's`、`Cherry Blossom`）；主页面 wikitext
/// 列出全部披风，各条目 wikitext 的 `api` 字段给出别名，2026-12-19 核对，
/// 共 48 个真实接口别名。这是 Wiki 的中文译名，不是 Mojang 官方发布的游戏内
/// 本地化文案（官方语言文件里与披风有关的只有通用词 `options.modelPart.cape`
/// ＝「披风」，没有逐件披风的名字）；将来官方若有正式译名，只需改右边的中文，
/// 左边的别名不用动。专名（Mojang、Crowdin、Scrolls 等）保留原文，只把「披风」
/// 及修饰词译成中文。
///
/// 表里只有最后一行的 `15th` 不是 Wiki 列出的接口别名：它只是给省略
/// `Anniversary` 的周年简写留的便利兜底，与 `15th Anniversary` 显示同一个中文名。
/// 其余 48 行与 Wiki 的接口别名及中文名逐条对应，不另造别名；表按类别分组，
/// 顺序不影响查表结果。
const CAPE_NAMES: &[(&str, &str)] = &[
    // 常规与活动披风：迁移、平台奖励、周年与各类活动。
    ("Pan", "薄煎饼披风"),
    ("Migrator", "迁移者披风"),
    ("Vanilla", "原版披风"),
    ("Common", "普通披风"),
    ("Founder's", "创始人披风"),
    ("Purple Heart", "紫色心形披风"),
    ("Copper", "铜披风"),
    ("Cherry Blossom", "樱花披风"),
    ("15th Anniversary", "15周年纪念披风"),
    ("Menace", "入侵披风"),
    ("Follower's", "追随者披风"),
    ("MCC 15th Year", "MCC 15周年披风"),
    ("Zombie Horse", "僵尸马披风"),
    ("Yearn", "渴望披风"),
    ("Home", "家园披风"),
    ("Builder", "建造者披风"),
    ("Twisted", "扭曲披风"),
    ("Hero", "英雄披风"),
    ("Aurora", "极光披风"),
    ("Snow Golem", "雪傀儡披风"),
    ("Moonlight Trail", "Moonlight Trail披风"),
    ("Crafter", "工匠披风"),
    ("Minecraft Experience", "Minecraft Experience披风"),
    // MINECON 参与者披风：各届线下 MINECON 发给到场参与者的披风。
    ("Minecon2011", "MINECON 2011参与者披风"),
    ("Minecon2012", "MINECON 2012参与者披风"),
    ("Minecon2013", "MINECON 2013参与者披风"),
    ("Minecon2015", "MINECON 2015参与者披风"),
    ("Minecon2016", "MINECON 2016参与者披风"),
    // 社区贡献披风：翻译者、赛事与社区项目。
    ("Translator", "Crowdin翻译者披风"),
    ("Translator-Chinese", "Crowdin中文翻译者披风"),
    ("ScrollsChamp", "Scrolls披风"),
    ("MapMaker", "Realms地图制作者披风"),
    ("Moderator", "Mojira管理者披风"),
    // Mojang 职员披风。
    ("Mojang Office", "Mojang办公室披风"),
    ("Mojang", "Mojang披风"),
    ("Mojang-old", "旧版Mojang披风"),
    ("Mojang-new", "Mojang Studios披风"),
    // 其他披风：纪念、特殊发放，以及以个人或工作室命名的披风。
    ("MillionthSale", "一百万披风"),
    ("dannyBstyle", "dB披风"),
    ("cheapsh0t", "cheapsh0t的披风"),
    ("JulianClark", "雪人披风"),
    ("Valentine", "情人节披风"),
    ("MrMessiah", "黑桃披风"),
    ("Turtle", "海龟披风"),
    ("Birthday", "生日披风"),
    ("Prismarine", "海晶石披风"),
    ("Cobalt", "Cobalt披风"),
    ("Oxeye", "Oxeye披风"),
    // 以下是便利兜底，不是 Wiki 列出的接口别名：`15th` 只是 `15th Anniversary`
    // 省略 `Anniversary` 的简写，映射到同一个中文名。
    ("15th", "15周年纪念披风"),
];

/// 把披风别名收成用来查表的键：只留字母和数字，统一小写。
///
/// 接口给的是 `Minecon2012` 这种连写，但同一件披风在别的资料里也会写成
/// `Minecon 2012`、`minecon_2012`、`15th-anniversary`，或者把 `Founder's`
/// 写成 `Founders`。空格、标点和大小写不该决定玩家看到的是中文还是英文。
/// 撇号（直撇号与弯撇号）不是字母数字，会一并滤掉，所以带不带撇号都能命中。
fn normalize_cape_alias(alias: &str) -> String {
    alias
        .trim()
        .chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(|ch| ch.to_lowercase())
        .collect()
}

/// 查表：认识的别名给出中文名，不认识就交还 None，让调用方走原样显示的兜底。
fn translate_cape_alias(alias: &str) -> Option<&'static str> {
    let key = normalize_cape_alias(alias);
    if key.is_empty() {
        return None;
    }
    CAPE_NAMES
        .iter()
        .find(|(name, _)| normalize_cape_alias(name) == key)
        .map(|(_, label)| *label)
}

/// 预览格子里那行名字：认识的翻成中文，不认识的原样显示，没给名字就按序号叫「披风 N」。
///
/// - 未知别名保留原文（只去掉首尾空白）：可能是官方新出的披风，或第三方改过的
///   档案；把英文原样摆出来，玩家至少还认得出是哪一件，比显示一格空白或把内部
///   id 露出来强。
/// - 接口没回 `alias`、回了 null，或者只给了空白，就继续用原来的「披风 N」。
///   序号从 1 起、按接口返回的顺序数，只在这个兜底里出现，绝不当成 id 发给服务端。
fn cape_label(alias: Option<&str>, index: usize) -> String {
    let Some(raw) = alias.map(str::trim).filter(|text| !text.is_empty()) else {
        return format!("披风 {}", index + 1);
    };
    match translate_cape_alias(raw) {
        Some(name) => name.to_string(),
        None => raw.to_string(),
    }
}

/// 把接口给的披风清单整理成预览格子：名字翻成中文，id 原样留着。
///
/// 取图单独作为参数传进来，是为了让测试能不走网络地核对「格子显示的名字」与
/// 「点下去回传的 id」；真正取图仍走 `fetch_cape`，网络行为一点没变。
fn cape_arts(
    capes: &[Cape],
    fetch: impl Fn(&str) -> Option<(usize, usize, Vec<u8>)>,
) -> Vec<CapeArt> {
    capes
        .iter()
        .enumerate()
        .map(|(index, cape)| CapeArt {
            // id 是换披风时回给官方接口的 capeId，必须原样保留；名字只是给人看的，
            // 译名和兜底的「披风 N」都不能顶替它。
            id: cape.id.clone(),
            label: cape_label(cape.alias.as_deref(), index),
            active: cape.active,
            pixels: fetch(&cape.url),
        })
        .collect()
}

/// 档案 + 皮肤原图，一次凑齐。
fn snapshot(wardrobe: Wardrobe) -> Snapshot {
    let bytes = wardrobe.active_skin().and_then(|skin| {
        match skinservice::fetch_skin_png(&skin.url) {
            Ok(bytes) => Some(bytes),
            Err(e) => {
                // 这里以前是 `.ok()`：贴图取不到时卡片只是安静地退回首字母，
                // 日志里一个字都没有。12-05 那次收紧把贴图地址打哑了半个多月，
                // 就是这么过去的。地址是公开的贴图地址，没有令牌。
                aicraft_core::logging::debug(format!(
                    "皮肤贴图未能获取：{}（{}）",
                    skin.url, e
                ));
                None
            }
        }
    });
    let skin = bytes.as_ref().and_then(|bytes| {
        match aicraft_core::png::decode(bytes) {
            Ok(image) if image.width == 64 && image.height >= 32 => {
                Some((image.width, image.height, image.rgba))
            }
            Ok(image) => {
                aicraft_core::logging::debug(format!(
                    "皮肤贴图尺寸不合：{}×{}",
                    image.width, image.height
                ));
                None
            }
            Err(e) => {
                aicraft_core::logging::debug(format!("皮肤贴图无法解码：{}", e));
                None
            }
        }
    });
    let capes = cape_arts(&wardrobe.capes, fetch_cape);
    Snapshot {
        wardrobe,
        skin,
        raw: bytes,
        capes,
    }
}

/// 下载一张披风图。失败就当没有，不让整张卡片跟着挂掉。
///
/// 披风图常见 64×32、46×22、22×17 甚至 10×16 —— 尺寸五花八门，只要不是
/// 空图都收。它不是拿去上传的，只是拿来当缩略图。
fn fetch_cape(url: &str) -> Option<(usize, usize, Vec<u8>)> {
    let bytes = match skinservice::fetch_skin_png(url) {
        Ok(bytes) => bytes,
        Err(e) => {
            // 同 `snapshot`：这里原先是 `.ok()?`，一件披风没图就只是格子空着，
            // 日志里看不出是下载失败、解码失败还是切不出后背那一片。
            aicraft_core::logging::debug(format!("披风贴图未能获取：{}（{}）", url, e));
            return None;
        }
    };
    let image = match aicraft_core::png::decode(&bytes) {
        Ok(image) => image,
        Err(e) => {
            aicraft_core::logging::debug(format!("披风贴图无法解码：{}（{}）", url, e));
            return None;
        }
    };
    match cape_art(image) {
        Some(art) => Some(art),
        None => {
            aicraft_core::logging::debug(format!("披风贴图里找不到后背那一片：{}", url));
            None
        }
    }
}

/// 从一张披风贴图里切出「后背」那一片。
///
/// 官方披风是 64×32 的展开图：后背、里面、两侧的边并排躺在同一张图里，
/// 真正从身后看到的就是 x 1..11、y 1..17 这一块（10 宽 16 高，竖着的
/// 长方形）。按坐标切，得到的就是官网展示的那张画。
///
/// 别的尺寸（有的披风站只给一小块）按不透明边界猜一次：切掉四周的透明
/// 留白，再取左边那片。
fn cape_art(image: aicraft_core::png::Image) -> Option<(usize, usize, Vec<u8>)> {
    if let Some(back) = official_back(&image) {
        return Some(back);
    }
    trim_opaque(image).and_then(keep_the_back)
}

/// 官方 64×32 布局里后背那一片。尺寸不对就返回 None，交给猜的那条路。
fn official_back(image: &aicraft_core::png::Image) -> Option<(usize, usize, Vec<u8>)> {
    // 后背固定落在 (1,1)-(11,17)；图比这小说明不是这套布局。
    const LEFT: usize = 1;
    const TOP: usize = 1;
    const RIGHT: usize = 11;
    const BOTTOM: usize = 17;
    if image.width <= RIGHT || image.height <= BOTTOM {
        return None;
    }
    let mut rgba = Vec::with_capacity((RIGHT - LEFT) * (BOTTOM - TOP) * 4);
    for y in TOP..BOTTOM {
        for x in LEFT..RIGHT {
            rgba.extend_from_slice(&image.pixel(x, y));
        }
    }
    Some((RIGHT - LEFT, BOTTOM - TOP, rgba))
}

/// 从「一整条摊开的布」里留下后背那一片。
///
/// 披风贴图是展开图：后背、里面、左右两条边并排躺在同一张图里。整张铺进
/// 缩略图会得到一条横的、左右花纹不一样的怪东西 —— 那就是两张面贴在一起。
/// 游戏里真正从身后看到的是最左边那一片，宽高约 10:16，是竖着的长方形。
fn keep_the_back(piece: (usize, usize, Vec<u8>)) -> Option<(usize, usize, Vec<u8>)> {
    let (width, height, rgba) = piece;
    let back = back_width(width, height);
    if back >= width {
        return Some((width, height, rgba));
    }
    let mut out = Vec::with_capacity(back * height * 4);
    for y in 0..height {
        let start = y * width * 4;
        out.extend_from_slice(&rgba[start..start + back * 4]);
    }
    Some((back, height, out))
}

/// 后背那一片的宽度。
///
/// 正版披风的后背是 10×16，占宽高比约 0.63；连上里面那一面并排摊开就是
/// 约 1.25。所以「明显比这个比例宽」的图按并排两片算，从中间劈开；
/// 本来就竖着的（有的披风站只给一块后背）原样留着，不去猜。
fn back_width(width: usize, height: usize) -> usize {
    if height == 0 || width * 10 <= height * 9 {
        return width;
    }
    width / 2
}

/// 把图四周的透明边切掉。
///
/// 披风贴图是「一块布摊平」，真正有颜色的只占左上角一小块，四周全是透明。
/// 直接整张铺进缩略图，图案会小得像一粒米。切到不透明边界之后，
/// 不管这张图是 64×32 还是 22×17，缩略图里都是一块填满的布。
fn trim_opaque(image: aicraft_core::png::Image) -> Option<(usize, usize, Vec<u8>)> {
    let (width, height) = (image.width, image.height);
    if width == 0 || height == 0 {
        return None;
    }
    let mut left = width;
    let mut top = height;
    let mut right = 0;
    let mut bottom = 0;
    for y in 0..height {
        for x in 0..width {
            if image.pixel(x, y)[3] > 8 {
                left = left.min(x);
                top = top.min(y);
                right = right.max(x);
                bottom = bottom.max(y);
            }
        }
    }
    if left > right || top > bottom {
        return None;
    }
    let (w, h) = (right - left + 1, bottom - top + 1);
    let mut rgba = Vec::with_capacity(w * h * 4);
    for y in top..=bottom {
        for x in left..=right {
            rgba.extend_from_slice(&image.pixel(x, y));
        }
    }
    Some((w, h, rgba))
}

/// 一张卡片要用到的这一行的信息。
pub struct Row<'a> {
    pub uuid: &'a str,
    pub name: &'a str,
    pub kind: &'a str,
    pub selected: bool,
    pub can_refresh: bool,
    /// 这个账号正在续期：卡片上那颗按钮要转圈，不能还是原样一句话。
    pub refreshing: bool,
    /// 这个账号的材质能不能在这里改。皮肤站账号是 false：端点不同，
    /// 与其猜错一次写坏别人的站，不如把按钮收起来。
    pub editable: bool,
    pub skin: Option<&'a egui::TextureHandle>,
    /// 纯离线名字：身上没有服务器给的材质，原版按 UUID 挑 Steve 或 Alex。
    pub offline: bool,
}

/// 卡片外框。留白和圆角固定，跟选没选中无关。
///
/// egui 的 `Frame::begin` 会把 `stroke.width` 算进 `total_margin` 再从可用区域
/// 里扣掉，所以描边一旦交给 Frame，选中卡的内容就会比没选中的往里缩
/// 0.6px —— 两张卡上下挨着，一眼能看出内容错位。这里干脆让 Frame 不带描边，
/// 边框由 [`card_border`] 交给调用方自己画，粗细只影响那一笔画在哪儿，不动布局。
fn card_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(theme::card_fill())
        .corner_radius(egui::CornerRadius::same(theme::CARD_RADIUS))
        .inner_margin(egui::Margin::symmetric(14, 11))
}

/// 卡片边框那一笔：选中实一些，只展开不选中时虚一些，都没有就是普通描边。
fn card_border(selected: bool, expanded: bool) -> egui::Stroke {
    if selected {
        egui::Stroke::new(1.6, theme::accent_fill())
    } else if expanded {
        egui::Stroke::new(1.0, theme::accent_fill().gamma_multiply(0.40))
    } else {
        egui::Stroke::new(1.0, theme::BORDER)
    }
}

/// 圆角半径，外框和描边得用同一个值才对得上。
const CARD_RADIUS: u8 = theme::RADIUS_CARD;

/// 卡片头部被点了一下之后该做什么。
///
/// 分两片：左边大片是「用这个账号」，右边那截箭头才是展开。已经是当前
/// 账号时再点一次什么都不做 —— 换账号会把这张卡挪到列表最前面，手滑
/// 点一下就把顺序搅一遍，不值当。
fn header_action(body: bool, arrow: bool, selected: bool, busy: bool) -> Option<Action> {
    if busy {
        return None;
    }
    if arrow {
        return Some(Action::Toggle);
    }
    if body && !selected {
        return Some(Action::Use);
    }
    None
}

/// 画一张账号卡片。展开状态下把皮肤与披风都摆进来。
pub fn card(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    state: &mut State,
    row: Row<'_>,
    busy: bool,
    mut offline_skin: Option<(&mut crate::offline_skin_ui::Panel, &Path)>,
) -> Option<Action> {
    let expanded = state.is_expanded(row.uuid);
    // 离线名字那张默认皮肤不再摆进卡片（卡片上只剩「删掉」这一件事），
    // 所以也不用按 UUID 现烤一张贴上来了。
    let tex = state.texture(ctx, row.uuid);
    let cape_tex = if expanded {
        state.cape_textures(ctx, row.uuid)
    } else {
        HashMap::new()
    };
    // 本地皮肤库：缩略图与条目。展开着才读，收起时一个文件都不碰。
    let (lib_tex, lib_items, lib_error) = if expanded {
        let tex = state.lib_textures(ctx, row.uuid);
        let lib = state.library(row.uuid);
        let items: Vec<(String, String, Variant)> = lib
            .items()
            .iter()
            .map(|item| (item.id.clone(), item.name.clone(), item.variant))
            .collect();
        (tex, items, lib.error.clone())
    } else {
        (HashMap::new(), Vec::new(), None)
    };

    let mut variant = Variant::Classic;
    let mut loading = false;
    let mut note: Option<(String, bool)> = None;
    let mut error: Option<String> = None;
    let mut expired = false;
    let mut capes: Vec<(String, String, bool, f32)> = Vec::new();
    let mut has_wardrobe = false;
    let mut has_skin = false;
    if let Some(room) = state.room_ref(row.uuid) {
        variant = room.variant;
        loading = room.loading;
        note = room.note.clone();
        error = room.error.clone();
        expired = room.expired;
        has_wardrobe = room.wardrobe.is_some();
        has_skin = room.has_skin();
        for art in room.capes.iter() {
            capes.push((art.id.clone(), art.label.clone(), art.active, art.aspect()));
        }
    }

    let mut action: Option<Action> = None;
    let mut picked_variant = variant;

    // 底色一律是白卡：换个底色会让整张卡在页面里跳出来，而且展开之后
    // 内容一多，浅绿底反而看不清。选中与否只由边框说。
    let frame = card_frame();
    let card = frame.show(ui, |ui| {
        ui.set_min_width(ui.available_width());

        let width = ui.available_width();
        let (head, _) = ui.allocate_exact_size(Vec2::new(width, 34.0), Sense::hover());
        // 头部切成两片：左边这一大片是「用这个账号启动」，右边那一小截
        // 箭头才展开。展开会去网上拉档案，是个重动作，不该藏在整张卡
        // 底下 —— 想换账号的人一按就换，想看皮肤的人去点箭头。
        let arrow_w = 34.0;
        let body = egui::Rect::from_min_max(
            head.min,
            egui::pos2(head.right() - arrow_w, head.bottom()),
        );
        let arrow = egui::Rect::from_min_max(
            egui::pos2(head.right() - arrow_w, head.top()),
            head.max,
        );
        // 同一个滚动区里每张卡都走这同一个 ui，id 得带上 uuid 才不打架。
        let body_resp = ui.interact(
            body,
            ui.scope_id().with(("card-body", row.uuid)),
            Sense::click(),
        );
        // 不挂悬浮提示：箭头本身就是「这一块能点开」的通用记号，
        // 鼠标一停就弹个白框，反而把卡片挡住一小块。
        let arrow_resp = ui.interact(
            arrow,
            ui.scope_id().with(("card-arrow", row.uuid)),
            Sense::click(),
        );
        let (body_resp, arrow_resp) = if busy {
            (body_resp, arrow_resp)
        } else {
            (
                body_resp.on_hover_cursor(egui::CursorIcon::PointingHand),
                arrow_resp.on_hover_cursor(egui::CursorIcon::PointingHand),
            )
        };
        let avatar = egui::Rect::from_center_size(
            egui::pos2(head.left() + 14.0, head.center().y),
            Vec2::splat(26.0),
        );
        theme::draw_avatar(ui, avatar, row.name, row.skin);

        let text_left = avatar.right() + 10.0;
        // 正在续期时头部右侧多一枚小圈：那颗按钮只在展开的正文里，
        // 玩家把卡片收起来之后就什么都没了 —— 又开始「看不出在不在跑」。
        let mark_w = header_mark_width(row.refreshing);
        let clip = egui::Rect::from_min_max(
            egui::pos2(text_left, head.top()),
            egui::pos2(head.right() - arrow_w - mark_w, head.bottom()),
        );
        let painter = ui.painter().with_clip_rect(clip);
        let name_color = if row.selected {
            theme::accent_strong()
        } else {
            theme::TEXT
        };
        painter.text(
            egui::pos2(text_left, head.center().y - 1.0),
            egui::Align2::LEFT_BOTTOM,
            row.name,
            egui::FontId::new(13.0, egui::FontFamily::Proportional),
            name_color,
        );
        painter.text(
            egui::pos2(text_left, head.center().y + 1.0),
            egui::Align2::LEFT_TOP,
            row.kind,
            egui::FontId::new(10.0, egui::FontFamily::Proportional),
            theme::TEXT_FAINT,
        );
        if row.refreshing {
            let slot = egui::Rect::from_center_size(
                egui::pos2(head.right() - arrow_w - 12.0, head.center().y),
                Vec2::splat(13.0),
            );
            ui.put(
                slot,
                egui::Spinner::new().size(13.0).color(theme::accent_fill()),
            );
        }
        // 展开 / 收起交给 CollapsingState：它自带一段 openness 动画，
        // 也会记住上一次完全展开时的高度，用来逐帧裁出正在长出来的那截。
        let state_id = ui.scope_id().with(("card-open", row.uuid));
        let mut collapsing =
            egui::collapsing_header::CollapsingState::load_with_default_open(
                ui.ctx(),
                state_id,
                false,
            );
        if collapsing.is_open() != expanded {
            // 外面改了主意（换了展开的那一张、或者自己收起）：先让动画跟上。
            collapsing.set_open(expanded);
        }
        let openness = collapsing.openness(ui.ctx());

        let arrow_hot = theme::hover_t(
            ui.ctx(),
            arrow_resp.id.with("hover"),
            arrow_resp.hovered() && !busy,
        );
        if arrow_hot > 0.0 {
            ui.painter().rect_filled(
                arrow.shrink(4.0),
                egui::CornerRadius::same(theme::CARD_RADIUS),
                theme::hover_fill(egui::Color32::TRANSPARENT, theme::BG_BOTTOM, arrow_hot),
            );
        }
        chevron(
            ui.painter(),
            egui::pos2(arrow.center().x, head.center().y),
            openness,
            theme::hover_fill(theme::TEXT_WEAK, theme::TEXT, arrow_hot),
        );
        if let Some(picked) = header_action(
            body_resp.clicked(),
            arrow_resp.clicked(),
            row.selected,
            busy,
        ) {
            action = Some(picked);
        }

        // 动画没在跑、也还没开：这一帧什么都不用画。
        if !expanded && openness <= 0.0 {
            return;
        }

        // 展开动画交给 CollapsingState：它按 openness 逐帧裁出正在长出来的
        // 那截高度，所以下面这一整块照常画，露多少由它决定。
        collapsing.show_body_unindented(ui, |ui| {
            ui.add_space(9.0);
            let seam = egui::Rect::from_min_size(
                egui::pos2(ui.max_rect().left(), ui.cursor().top()),
                Vec2::new(width, 1.0),
            );
            ui.painter().rect_filled(seam, 0.0, theme::BORDER);
            // 档案还没回来：中间什么都不摆，只留一个转圈和底下两颗按钮。
            // 半截内容（空白的预览框、「还没读到」）并排放着，看着像已经失败了。
            if waits_for_wardrobe(&row, loading) {
                ui.add_space(11.0);
                let (rect, _) =
                    ui.allocate_exact_size(Vec2::new(width, SKELETON_H), Sense::hover());
                ui.put(
                    rect,
                    egui::Spinner::new().size(24.0).color(theme::accent_fill()),
                );
                actions_row(ui, &row, busy, loading, false, expired, &mut action);
                return;
            }

            // 离线名字：材质不走正版皮肤服务，但启动器自己可以给它配一张
            // 本地皮肤。展开区直接内嵌完整的离线皮肤设置（与「离线账户」页
            // 的面板同一份内容，只是不套外层卡片），作用于这个已保存的账户；
            // 下面仍只有「从本机移除」。
            if row.offline {
                ui.add_space(11.0);
                if let Some((panel, accounts_dir)) = offline_skin.as_mut()
                    && let Some(outcome) =
                        panel.ui_inline(ui, ctx, accounts_dir, row.uuid, row.name)
                {
                    action = Some(Action::OfflineSkin(outcome));
                }
                ui.add_space(9.0);
                actions_row(ui, &row, busy, loading, false, expired, &mut action);
                return;
            }

            // 皮肤站账号：材质要去皮肤站自己的网站上改，这里没有可摆的东西，
            // 也不该摆 —— 一个换了也不会生效的预览框比空着更误导。只留底下
            // 那两颗真正对这个账号有用的按钮：续期、从本机移除。
            if is_skin_station(&row) {
                ui.add_space(9.0);
                actions_row(ui, &row, busy, loading, false, expired, &mut action);
                return;
            }

            ui.add_space(11.0);
            ui.horizontal_top(|ui| {
                let (rect, _) = ui.allocate_exact_size(skin_preview_size(), Sense::hover());
                let aspect = state.skin_aspect(row.uuid);
                skin_preview(ui.painter(), rect, tex, row.name, aspect);
                ui.add_space(14.0);
                ui.vertical(|ui| {
                    ui.set_min_width((width - 170.0).max(200.0));
                    ui.add_space(7.0);
                    ui.horizontal(|ui| {
                        // 间距自己排：默认的 9px 会让「模型」和第一个圆点、
                        // 上一个选项的字和下一个圆点糊成一串。圆点跟它自己的
                        // 文字是连在一起的，所以两段之间要留得比段内更宽。
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.label(
                            egui::RichText::new("模型")
                                .size(11.0)
                                .color(theme::TEXT_FAINT),
                        );
                        for option in [Variant::Classic, Variant::Slim] {
                            ui.add_space(MODEL_ROW_GAP);
                            if theme::radio(ui, picked_variant == option, option.label()).clicked() {
                                picked_variant = option;
                            }
                        }
                    });
                    if row.editable {
                        ui.add_space(7.0);
                        // 三颗按钮等宽铺满这一行。各按文字撑宽的话，
                        // 「恢复默认皮肤」比「上传皮肤…」宽出一截，三颗挤在
                        // 左边、右边空一块，看着是歪的。
                        //
                        // 宽度照着上面那句 set_min_width 算，不用
                        // ui.available_width()：这一层 Ui 的 max_rect 比卡片
                        // 本身宽，拿它算会把按钮撑出卡片右沿。
                        let column_w = (width - 170.0).max(200.0);
                        let button_w =
                            ((column_w - SMALL_BUTTON_GAP * 2.0) / 3.0).max(0.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = SMALL_BUTTON_GAP;
                            if small_button_w(ui, "上传皮肤…", !busy && !loading, button_w)
                                .clicked()
                            {
                                action = Some(Action::Pick);
                            }
                            if small_button_w(
                                ui,
                                "存入皮肤库",
                                !busy && !loading && has_skin,
                                button_w,
                            )
                            .clicked()
                            {
                                action = Some(Action::SaveTemplate);
                            }
                            if small_button_w(ui, "恢复默认皮肤", !busy && !loading, button_w)
                                .clicked()
                            {
                                action = Some(Action::ResetSkin);
                            }
                        });
                    }
                });
            });
            // 档案读回来了，贴图却没下来：以前这里只有一张空预览框，玩家看不出
            // 是「还没好」还是「就是没有」。读档案本身失败的情形已经有红字，
            // 这一行只管剩下那种安静的空。
            if skin_texture_missing(has_wardrobe, tex.is_some(), error.is_some()) {
                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new("未能获取皮肤贴图，预览暂不可用。")
                        .size(11.0)
                        .color(theme::TEXT_FAINT),
                );
            }
            // 皮肤站账号到此为止：披风只能在官方那边换。
            if !row.editable {
                return;
            }

            // 皮肤库紧跟在皮肤按钮下面：它管的就是上面那块皮肤，
            // 放到披风后面会被一串披风顶到看不见的地方。
            ui.add_space(12.0);
            library_section(
                ui,
                state,
                row.uuid,
                Shelf {
                    items: &lib_items,
                    tex: &lib_tex,
                    error: lib_error.as_deref(),
                    enabled: !busy && !loading,
                },
                &mut action,
            );
            ui.add_space(12.0);
            let wearing_none = !capes.iter().any(|(_, _, active, _)| *active);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("披风")
                        .size(11.0)
                        .color(theme::TEXT_FAINT),
                );
                if !capes.is_empty() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // 「不披」本质上是摘掉披风，不是一件披风。放在格子里会让
                        // 那一格没有缩略图，整行高度就参差了 —— 挪到标题行右侧。
                        if small_button(ui, "取消披风", !busy && !loading && !wearing_none).clicked() {
                            action = Some(Action::Cape(String::new()));
                        }
                    });
                }
            });
            ui.add_space(4.0);
            if !has_wardrobe {
                ui.label(
                    egui::RichText::new("读取账号资料后，这里会列出你拥有的披风。")
                        .size(11.0)
                        .color(theme::TEXT_FAINT),
                );
            } else if capes.is_empty() {
                ui.label(
                    egui::RichText::new("这个账号名下暂无披风。")
                        .size(11.0)
                        .color(theme::TEXT_FAINT),
                );
            } else {
                // 一行摆几件由宽度决定，格间距再按剩下的空间摊平：凑满一行时
                // 最后一件的右边缘正好压在这块内容区的右边（和「取消披风」
                // 那颗按钮齐平）。用 horizontal_wrapped 的话间距是固定的，
                // 差几个像素就空出一条歪的右边线。
                let (cols, gap) = cape_columns(ui.available_width());
                for row_capes in capes.chunks(cols) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        for (id, label, active, aspect) in row_capes {
                            let art = cape_tex.get(id).copied();
                            if cape_chip(ui, label, art, *aspect, *active, !busy && !loading)
                                .clicked()
                            {
                                action = Some(Action::Cape(id.clone()));
                            }
                        }
                    });
                    ui.add_space(8.0);
                }
                // 和皮肤预览同理：格子空着而不说一句，看着像这些披风本来就没有图。
                if cape_art_missing(&capes, &cape_tex) {
                    ui.label(
                        egui::RichText::new("部分披风的预览图未能获取。")
                            .size(11.0)
                            .color(theme::TEXT_FAINT),
                    );
                }
            }
            if let Some((text, bad)) = note.clone() {
                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new(text)
                        .size(11.0)
                        .color(if bad { theme::DANGER } else { theme::TEXT_WEAK }),
                );
            }
            if let Some(text) = error.clone() {
                ui.add_space(8.0);
                // 这一行只留红字：修它的那颗按钮在底下那一行。
                // 两颗按钮并排放着，玩家得先试错一次才知道该按哪颗。
                ui.label(egui::RichText::new(text).size(11.0).color(theme::DANGER));
            }
            ui.add_space(10.0);
            actions_row(ui, &row, busy, loading, error.is_some(), expired, &mut action);
        });
    });
    // 边框自己画：交给 Frame 会把描边宽度算进布局，两张卡的内容就错开了。
    ui.painter().rect_stroke(
        card.response.rect,
        egui::CornerRadius::same(CARD_RADIUS),
        card_border(row.selected, expanded),
        egui::StrokeKind::Inside,
    );

    if picked_variant != variant {
        state.room(row.uuid).variant = picked_variant;
    }
    if let Some(room) = state.rooms.get_mut(row.uuid)
        && !matches!(action, Some(Action::Toggle)) {
        // 展开 / 收起之外的动作都算动过这张卡：旧提示先撤掉，
        // 免得上一句「已经换好了」一直挂在新结果上。
        room.note = None;
    }
    action
}

/// 皮肤站账号：材质在人家站上改，启动器这边既不读也不写。
fn is_skin_station(row: &Row<'_>) -> bool {
    !row.offline && !row.editable
}

/// 把一张皮肤贴图裁出那张脸，烤成一张纹理。
///
/// 格子里放的是脸，不是整张展开图 —— 64×64 缩到 44 像素，五官会糊成
/// 一团色块。边长不固定：没有外层的脸是 32，带 3D 层的是 40（四周还留了
/// 一圈），所以得从字节数反推。
fn skin_face_texture(
    ctx: &egui::Context,
    png: &[u8],
    name: &str,
) -> Option<egui::TextureHandle> {
    let head = aicraft_core::skin::head_from_skin_png(png).ok()?;
    let side = ((head.len() / 4) as f64).sqrt() as usize;
    if side < 8 || side * side * 4 != head.len() {
        return None;
    }
    let image = egui::ColorImage::from_rgba_unmultiplied([side, side], &head);
    Some(ctx.load_texture(name, image, egui::TextureOptions::NEAREST))
}

/// 正文该先让位给转圈吗。
///
/// 只有「真要去拉档案」的账号才等：离线名字的皮肤是本地按 UUID 挑的，
/// 皮肤站账号压根不去拉，它们一展开就该看见东西。
fn waits_for_wardrobe(row: &Row<'_>, loading: bool) -> bool {
    loading && row.editable
}

/// 该不该说那句「预览暂不可用」。
///
/// 三个条件缺一不可：档案读回来了（否则是还没好，不是没有）、贴图纹理没
/// 烤出来、而且读档案本身没有报错（报错已经有红字，不必再说一遍）。
fn skin_texture_missing(has_wardrobe: bool, has_tex: bool, has_error: bool) -> bool {
    has_wardrobe && !has_tex && !has_error
}

/// 有没有哪件披风没烤出缩略图。
fn cape_art_missing(
    capes: &[(String, String, bool, f32)],
    tex: &HashMap<String, egui::TextureId>,
) -> bool {
    capes.iter().any(|(id, ..)| !tex.contains_key(id))
}

/// 皮肤库那一块：标题 + 一排排模板格子。
///
/// 库里存的是「贴图 + 手臂粗细」，所以同一张脸配经典手臂和细手臂是两条，
/// 格子上得能看出区别 —— 名字下面缀一个「经典 / 细」的小字。
/// 画一块库要用的东西，凑一起免得参数排成长队。
struct Shelf<'a> {
    /// 这个账号的模板：id、名字、模型。
    items: &'a [(String, String, Variant)],
    /// 模板 id → 缩略图纹理。
    tex: &'a HashMap<String, egui::TextureId>,
    /// 读索引时的抱怨，摆在标题下面。
    error: Option<&'a str>,
    /// 有请求在飞的时候整块置灰。
    enabled: bool,
}

fn library_section(
    ui: &mut egui::Ui,
    state: &mut State,
    uuid: &str,
    shelf: Shelf<'_>,
    action: &mut Option<Action>,
) {
    let Shelf {
        items,
        tex,
        error,
        enabled,
    } = shelf;
    ui.label(egui::RichText::new("皮肤库").size(11.0).color(theme::TEXT_FAINT));
    ui.add_space(4.0);

    if let Some(text) = error {
        ui.label(egui::RichText::new(text).size(11.0).color(theme::DANGER));
        ui.add_space(4.0);
    }

    if items.is_empty() {
        ui.label(
            egui::RichText::new("尚未保存过皮肤。穿上喜欢的皮肤后，点「存入皮肤库」即可连同模型一并保存。")
                .size(11.0)
                .color(theme::TEXT_FAINT),
        );
        return;
    }

    // 只认这张卡所属账号的那一条：别的账号在改别的库，不该在这儿冒出一行输入框。
    let editing = state
        .editing()
        .filter(|(owner, _)| *owner == uuid)
        .map(|(_, id)| id.to_string());
    let (cols, gap) = cape_columns(ui.available_width());
    for line in items.chunks(cols) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for (id, name, variant) in line {
                let art = tex.get(id).copied();
                let response = template_chip(ui, name, *variant, art, enabled);
                if response.clicked() {
                    *action = Some(Action::ApplyTemplate(id.clone()));
                }
                if response.double_clicked() {
                    state.begin_edit(uuid, id);
                }
                egui::Popup::context_menu(&response)
                    .frame(theme::popup_frame())
                    .width(POPUP_W)
                    .show(|ui| {
                        ui.set_min_width(POPUP_W - 12.0);
                        ui.spacing_mut().item_spacing.y = 2.0;
                        if theme::popup_row(ui, "编辑", theme::TEXT) {
                            state.begin_edit(uuid, id);
                            ui.close();
                        }
                        if theme::popup_row(ui, "删除", theme::DANGER) {
                            *action = Some(Action::RemoveTemplate(id.clone()));
                            ui.close();
                        }
                    });
            }
        });
        ui.add_space(8.0);
    }

    // 编辑行摆成两排：格子里塞输入框会把整排高度撑得参差，而且格宽只有 96，
    // 名字长一点就看不见自己在打什么。上面名字与模型，下面三颗按钮。
    if let Some(id) = editing {
        let focus = state.take_edit_focus();
        let existing = tex.get(&id).copied();
        let mut commit = false;
        let mut cancel = false;
        let mut pick = false;
        if let Some(editor) = state.editor() {
            ui.horizontal(|ui| {
                // 左边那张脸：换过图就显示新的，没换就还是库里那张。
                let art = editor.tex.as_ref().map(|tex| tex.id()).or(existing);
                face_frame(ui, art);
                ui.add_space(8.0);
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("名字").size(11.0).color(theme::TEXT_FAINT));
                        let edit = ui.add(
                            egui::TextEdit::singleline(&mut editor.name)
                                .desired_width(EDIT_NAME_W)
                                .char_limit(aicraft_core::skinlib::NAME_MAX)
                                .font(egui::FontId::new(11.5, egui::FontFamily::Proportional)),
                        );
                        if focus {
                            edit.request_focus();
                        }
                        if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            commit = true;
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("模型").size(11.0).color(theme::TEXT_FAINT));
                        // 和卡片上那行一样：圆点自带 9px，横排默认间距也是 9px，
                        // 不隔开就读成一整串。
                        ui.spacing_mut().item_spacing.x = 0.0;
                        for variant in [Variant::Classic, Variant::Slim] {
                            ui.add_space(MODEL_ROW_GAP);
                            if theme::radio(ui, editor.variant == variant, variant.label()).clicked() {
                                editor.variant = variant;
                            }
                        }
                    });
                });
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if small_button(ui, "更换图片…", enabled).clicked() {
                    pick = true;
                }
                if small_button(ui, "保存", enabled).clicked() {
                    commit = true;
                }
                if small_button(ui, "取消", true).clicked() {
                    cancel = true;
                }
            });
        }
        if pick {
            *action = Some(Action::PickEditImage);
        } else if commit {
            if let Err(e) = state.commit_edit() {
                state.room(uuid).note = Some((e, true));
            }
        } else if cancel {
            state.cancel_edit();
        }
    }
}

/// 编辑行左边那张脸：44 像素的方框，和格子里那圈一样大。
fn face_frame(ui: &mut egui::Ui, art: Option<egui::TextureId>) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(44.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        egui::CornerRadius::same(theme::RADIUS_CONTROL),
        theme::BG_BOTTOM,
    );
    if let Some(art) = art {
        painter.image(
            art,
            rect.shrink(2.0),
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
    }
    painter.rect_stroke(
        rect,
        egui::CornerRadius::same(theme::RADIUS_CONTROL),
        egui::Stroke::new(1.0, egui::Color32::from_black_alpha(30)),
        egui::StrokeKind::Inside,
    );
}

/// 皮肤库里的一格：上面那张皮肤，下面名字与模型。
fn template_chip(
    ui: &mut egui::Ui,
    name: &str,
    variant: Variant,
    art: Option<egui::TextureId>,
    enabled: bool,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(chip_size(), Sense::click());
    let response = if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    };
    // 悬停时底色和描边一起在 120ms 里淡进来，不会「啪」地跳一格。
    let hot = theme::hover_t(
        ui.ctx(),
        response.id.with("hover"),
        response.hovered() && enabled,
    );
    let hovered = hot > 0.0;
    let painter = ui.painter();
    let corner = egui::CornerRadius::same(theme::RADIUS_CHIP);
    painter.rect(
        rect,
        corner,
        theme::hover_fill(
            egui::Color32::TRANSPARENT,
            theme::accent_fill().gamma_multiply(0.10),
            hot,
        ),
        egui::Stroke::new(
            1.0,
            if hovered {
                theme::accent_fill().gamma_multiply(0.45)
            } else {
                theme::BORDER
            },
        ),
        egui::StrokeKind::Inside,
    );

    // 皮肤贴图本身是正方形，整张缩进格子里就是一眼能认出的那个角色。
    let side = 44.0;
    let frame = egui::Rect::from_center_size(
        egui::pos2(rect.center().x, rect.top() + INNER + THUMB_H / 2.0),
        Vec2::splat(side),
    );
    painter.rect_filled(
        frame,
        egui::CornerRadius::same(theme::RADIUS_CHIP),
        theme::BG_BOTTOM,
    );
    if let Some(art) = art {
        painter.image(
            art,
            frame.shrink(2.0),
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
    }
    painter.rect_stroke(
        frame,
        egui::CornerRadius::same(theme::RADIUS_CHIP),
        egui::Stroke::new(1.0, egui::Color32::from_black_alpha(30)),
        egui::StrokeKind::Inside,
    );

    let band = egui::Rect::from_min_max(
        egui::pos2(rect.left() + INNER, rect.top() + INNER + THUMB_H + NAME_GAP),
        egui::pos2(rect.right() - INNER, rect.bottom() - INNER),
    );
    // 名字两行封顶，超出裁掉；模型缀在名字下面一行小字。
    let color = if enabled { theme::TEXT_WEAK } else { theme::TEXT_FAINT };
    let name_band = egui::Rect::from_min_max(band.min, egui::pos2(band.right(), band.bottom() - 13.0));
    let mut job = egui::text::LayoutJob::simple(
        name.to_string(),
        egui::FontId::new(11.0, egui::FontFamily::Proportional),
        color,
        name_band.width(),
    );
    job.halign = egui::Align::Center;
    // 一行放不下就补省略号：名字是玩家自己起的，长短不可控，
    // 硬裁会把最后一个字切掉半截。
    job.wrap.max_rows = 1;
    job.wrap.overflow_character = Some('…');
    let galley = painter.layout_job(job);
    let top = name_band.top() + ((name_band.height() - galley.size().y) / 2.0).max(0.0);
    painter.with_clip_rect(name_band.intersect(rect)).galley(
        egui::pos2(name_band.center().x, top),
        galley,
        color,
    );
    painter.text(
        egui::pos2(rect.center().x, band.bottom() - 6.0),
        egui::Align2::CENTER_CENTER,
        variant.label(),
        egui::FontId::new(9.5, egui::FontFamily::Proportional),
        theme::TEXT_FAINT,
    );
    response
}
/// 卡片最底下那一行：左边那颗「管登录」的按钮，右边「从本机移除」。
///
/// 左边只有一颗，但它一件事管四种情形：平时是「刷新登录状态」（顺手续个期），
/// 过期了是「重新登录」（续完再重读），读档案失败是「重试」（只重读），
/// 正在跑是「刷新中…」。分成两颗并排放着，玩家得先试错一次才知道按哪颗。
///
/// 正文还没回来的时候也要画这一行 —— 读档案只是一件事，玩家想撤回了
/// 照样该有地方点，不该被一个转圈钉在原地等。
fn actions_row(
    ui: &mut egui::Ui,
    row: &Row<'_>,
    busy: bool,
    loading: bool,
    failed: bool,
    expired: bool,
    action: &mut Option<Action>,
) {
    // 没有令牌可续的账号，「过期」这件事不是这颗按钮能修的：那就当普通失败，
    // 老老实实重读一遍，别顶着「重新登录」的牌子干另一件事。
    let expired = expired && row.can_refresh;
    ui.horizontal(|ui| {
        // 「用这个账号」不再单独占一颗按钮：卡片头部点一下就是它。
        // 出错时这颗按钮也得在：它是这张卡上唯一能把错误修好的地方。
        if row.can_refresh || failed {
            // 续一次期是两三个网络往返，一秒起步。这段时间里按钮只是变灰的话，
            // 玩家看不出「到底按到了没有」—— 转个圈、字换成进行时，才算回了话。
            if row.refreshing {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.add(egui::Spinner::new().size(13.0).color(theme::accent_fill()));
            }
            let label = login_label(row.refreshing, expired, failed);
            let usable = !busy && !loading && !row.refreshing;
            // 这颗按钮一件事管三种情形，靠按钮上的字自己说清楚，不再挂悬停提示。
            let button = small_button(ui, label, usable);
            if button.clicked() {
                *action = Some(if expired {
                    Action::RenewAndLoad
                } else if failed {
                    Action::Retry
                } else {
                    Action::Refresh
                });
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let remove = egui::Button::new(
                egui::RichText::new("从本机移除")
                    .size(11.5)
                    .color(theme::DANGER),
            )
            .fill(egui::Color32::TRANSPARENT)
            .stroke(egui::Stroke::new(1.0, theme::DANGER.gamma_multiply(0.45)))
            .corner_radius(egui::CornerRadius::same(theme::RADIUS_CONTROL))
            .min_size(Vec2::new(0.0, 26.0));
            if ui.add_enabled(!busy, remove).clicked() {
                *action = Some(Action::Remove);
            }
        });
    });
}

/// 卡片头部右侧要给转圈留多宽。
///
/// 不转的时候只留 2 像素（顶到箭头边上），转的时候让出 24 像素 ——
/// 名字的首行是画进这条 clip 里的，不留白就会被那枚小圈压住尾巴。
fn header_mark_width(refreshing: bool) -> f32 {
    if refreshing {
        24.0
    } else {
        2.0
    }
}

/// 那颗按钮在等回话时写的字。
///
/// 只把动词换成进行时、不换长度：按钮一宽一窄，跟它同一行的「从本机移除」
/// 会跟着左右横跳。多一个省略号，宽度差半颗字，眼睛几乎看不出来。
fn refresh_label(refreshing: bool) -> &'static str {
    if refreshing {
        "刷新中…"
    } else {
        "刷新登录状态"
    }
}

/// 令牌过期时那颗按钮该叫什么。
///
/// 「刷新登录状态」听着像顺手保养一下；过期了要玩家做的其实是重新登录一次。
/// 还是同一个动作，只是把「这是修问题的」说出来。
fn login_label(refreshing: bool, expired: bool, failed: bool) -> &'static str {
    if refreshing {
        refresh_label(true)
    } else if expired {
        "重新登录"
    } else if failed {
        "重试"
    } else {
        refresh_label(false)
    }
}

fn small_button(ui: &mut egui::Ui, text: &str, enabled: bool) -> egui::Response {
    small_button_w(ui, text, enabled, 0.0)
}

/// 同一套小按钮，但宽度可以定死。
///
/// 一排按钮各自按文字撑宽时，长的那颗会把短的挤成一小撮；要排得匀，
/// 就得先算好每颗该多宽，再一起画。
fn small_button_w(ui: &mut egui::Ui, text: &str, enabled: bool, width: f32) -> egui::Response {
    let button = egui::Button::new(egui::RichText::new(text).size(11.5))
        .fill(theme::BG_BOTTOM)
        .stroke(egui::Stroke::new(1.0, theme::BORDER))
        .corner_radius(egui::CornerRadius::same(theme::RADIUS_CONTROL))
        .min_size(Vec2::new(width, 27.0));
    ui.add_enabled(enabled, button)
}

/// 一排小按钮之间的固定间距。
const SMALL_BUTTON_GAP: f32 = 8.0;

/// 「模型」那一行里，标签与选项、选项与选项之间的距离。
///
/// 比圆点和它自己文字之间的 9px 宽，否则读起来是一整串。
const MODEL_ROW_GAP: f32 = 16.0;

/// 编辑行里名字输入框的宽度。按可用宽度撑满会把「保存 / 取消」挤出卡片。
const EDIT_NAME_W: f32 = 200.0;

/// 皮肤库格子右键菜单的宽度。
///
/// 菜单项只有「编辑」「删除」两三个字，egui 按文字定宽会给出一个窄条，
/// 左右几乎贴着边；给一个定宽让两项都撑开、右半边不空。
const POPUP_W: f32 = 116.0;

/// 一件披风：上面是那张披风图，下面是名字。
///
/// 披风图本身就是一块布，直接按原尺寸铺开会糊成一片；这里只取它
/// 左边那截「背面」，也就是游戏里从身后看过去的样子。
///
/// 名字放到图下面之后，格子宽度只由缩略图决定，比横着排一圈名字窄了
/// 一半多；长名字折成两行，超出两行的部分裁掉（宁可少一个字，也别让
/// 它把整张卡片撑高）。
fn cape_chip(
    ui: &mut egui::Ui,
    text: &str,
    art: Option<egui::TextureId>,
    aspect: f32,
    active: bool,
    enabled: bool,
) -> egui::Response {
    let color = if active {
        theme::accent_strong()
    } else {
        theme::TEXT_WEAK
    };
    let fill = if active {
        theme::accent_fill().gamma_multiply(0.14)
    } else {
        egui::Color32::TRANSPARENT
    };
    let border = if active {
        theme::accent_fill().gamma_multiply(0.45)
    } else {
        theme::BORDER
    };

    let thumb_w = thumb_width(aspect);
    let (rect, response) = ui.allocate_exact_size(chip_size(), Sense::click());
    let response = if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    };
    let painter = ui.painter();
    let corner = egui::CornerRadius::same(theme::RADIUS_CONTROL);
    painter.rect(
        rect,
        corner,
        fill,
        egui::Stroke::new(1.0, border),
        egui::StrokeKind::Inside,
    );

    // 预览图在上半，左右居中。
    if let Some(art) = art {
        let frame = egui::Rect::from_center_size(
            egui::pos2(rect.center().x, rect.top() + INNER + THUMB_H / 2.0),
            Vec2::new(thumb_w, THUMB_H),
        );
        // 图已经在 fetch 时切到不透明边界，所以整张铺满就是那块布。
        painter.image(
            art,
            frame,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
        painter.rect_stroke(
            frame,
            egui::CornerRadius::same(theme::RADIUS_CHIP),
            egui::Stroke::new(1.0, egui::Color32::from_black_alpha(30)),
            egui::StrokeKind::Inside,
        );
    }

    // 名字在下半，折行后居中；超出行高的部分裁掉，不往外顶。
    let band = egui::Rect::from_min_max(
        egui::pos2(rect.left() + INNER, rect.top() + INNER + THUMB_H + NAME_GAP),
        egui::pos2(rect.right() - INNER, rect.bottom() - INNER),
    );
    // 折行之后每一行都要各自居中：painter.layout 出来的是左对齐的 galley，
    // 整块挪到中间只会让最长那行贴边，短的那行（「15th」）还是偏左。
    let mut job = egui::text::LayoutJob::simple(
        text.to_string(),
        egui::FontId::new(11.0, egui::FontFamily::Proportional),
        if enabled { color } else { theme::TEXT_FAINT },
        band.width(),
    );
    job.halign = egui::Align::Center;
    let galley = painter.layout_job(job);
    let top = band.top() + ((band.height() - galley.size().y) / 2.0).max(0.0);
    // halign = Center 时 galley 里每一行都以 x = 0 为轴心展开，
    // 所以落点直接给格子的中线，不要再减半个宽度。
    painter
        .with_clip_rect(band)
        .galley(egui::pos2(rect.center().x, top), galley, color);
    response
}

/// 一格披风的宽度。全取同一个值，换行后列才对齐。
const CHIP_W: f32 = 96.0;
/// 卡片内边距。
const INNER: f32 = 8.0;
/// 预览图的高度。后背是 10:16 的竖条，宽度按比例换算。
const THUMB_H: f32 = 56.0;
/// 名字区的高度：11px 的字折两行刚好放得下。
const NAME_H: f32 = 30.0;
/// 图与名字之间的空隙。
const NAME_GAP: f32 = 6.0;

/// 一格披风占的大小。
/// 一排能摆几件披风、格与格之间留多宽。
///
/// 先按最小间距试算能放下几件，再把省下来的宽度平均塞进格缝里 —— 这样
/// 满行时最后一件的右边缘刚好落在内容区右边，跟标题行那颗按钮对齐。
/// 间距太宽会把格子拆得七零八落，所以最多到 GAP_MAX。
fn cape_columns(width: f32) -> (usize, f32) {
    let cols = ((width + GAP_MIN) / (CHIP_W + GAP_MIN)).floor().max(1.0) as usize;
    if cols <= 1 {
        return (1, 0.0);
    }
    let spare = width - cols as f32 * CHIP_W;
    let gap = (spare / (cols - 1) as f32).clamp(GAP_MIN, GAP_MAX);
    (cols, gap)
}

/// 格与格之间最少留这么宽。
const GAP_MIN: f32 = 8.0;

/// 摊平之后最多到这么宽，再宽就不像一排了。
const GAP_MAX: f32 = 40.0;

fn chip_size() -> Vec2 {
    Vec2::new(CHIP_W, INNER * 2.0 + THUMB_H + NAME_GAP + NAME_H)
}

/// 缩略图的宽度：按后背的宽高比换算，夹一个区间免得细成一条线。
fn thumb_width(aspect: f32) -> f32 {
    (THUMB_H * aspect).clamp(26.0, 46.0)
}

/// 箭头的两条胳膊在竖轴上的位置：(尖端, 两端)。
///
/// openness 从 0 走到 1，箭头就从「朝下」翻成「朝上」—— 跟着展开动画
/// 一起转，而不是到最后一帧才跳一下。
fn chevron_ys(center_y: f32, half: f32, openness: f32) -> (f32, f32) {
    // openness=0 时 reach 为正：尖端压在中心下面，箭头朝下（收起）。
    // openness=1 时 reach 变负：尖端翻到上面，箭头朝上（展开）。
    let reach = half * 0.55 * (1.0 - 2.0 * openness.clamp(0.0, 1.0));
    (center_y + reach, center_y - reach)
}

fn chevron(painter: &egui::Painter, center: egui::Pos2, openness: f32, color: egui::Color32) {
    let stroke = egui::Stroke::new(1.4, color);
    let half = 3.6;
    let (tip_y, base_y) = chevron_ys(center.y, half, openness);
    painter.line_segment(
        [egui::pos2(center.x - half, base_y), egui::pos2(center.x, tip_y)],
        stroke,
    );
    painter.line_segment(
        [egui::pos2(center.x, tip_y), egui::pos2(center.x + half, base_y)],
        stroke,
    );
}

/// 皮肤预览占多大一块。
///
/// 整张展开图是 64×64 的正方形（老皮肤 64×32 是横条），预览框按方形留，
/// 图自己按比例缩进去 —— 留成方形是为了老皮肤那一档不会把卡片撑扁。
pub fn skin_preview_size() -> Vec2 {
    Vec2::splat(PREVIEW_PX)
}

/// 预览框的边长。
pub const PREVIEW_PX: f32 = 116.0;

/// 读档案时中间那块留给转圈的高度。
///
/// 取预览框那么高，是为了档案回来、正文铺开时卡片不至于先矮后高跳一下。
const SKELETON_H: f32 = PREVIEW_PX + 12.0;

/// 皮肤预览：把整张展开图按原样摆出来，和官网那一页一样。
///
/// 不裁、不拼、不叠：帽子层、四肢展开图、背面全都在原位。玩家一眼就能
/// 看出这张皮到底画成什么样，而不是只看一张被裁过的脸。
///
/// 灰底一直留着：它把这块位置和白色卡片分开，有没有图都该在。图外面那圈
/// 深色细线则去掉 —— 展开图本身是整块像素画，套一圈线看着像相框。
pub(crate) fn skin_preview(
    painter: &egui::Painter,
    rect: egui::Rect,
    tex: Option<egui::TextureId>,
    name: &str,
    aspect: f32,
) {
    let corner = egui::CornerRadius::same(theme::RADIUS_CARD);
    painter.rect_filled(rect, corner, theme::BG_BOTTOM);
    let Some(tex) = tex else {
        // 没有图时多一圈描边：光一个字母飘着认不出这是预览位。
        painter.rect_stroke(
            rect,
            corner,
            egui::Stroke::new(1.0, theme::BORDER),
            egui::StrokeKind::Inside,
        );
        let letter = name
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_else(|| "?".to_string());
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            letter,
            egui::FontId::new(24.0, egui::FontFamily::Proportional),
            theme::accent_strong(),
        );
        return;
    };
    // 图按自己的宽高比缩进框里、居中，四周留一点灰底当留白。
    let inner = rect.shrink(8.0);
    let size = if aspect >= 1.0 {
        Vec2::new(inner.width(), inner.width() / aspect)
    } else {
        Vec2::new(inner.height() * aspect, inner.height())
    };
    let shown = egui::Rect::from_center_size(inner.center(), size);
    painter.image(
        tex,
        shown,
        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        egui::Color32::WHITE,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(uuid: &str, api_root: Option<&str>) -> StoredAccount {
        StoredAccount {
            uuid: uuid.to_string(),
            name: "Tester".to_string(),
            access_token: "token".to_string(),
            refresh_token: None,
            expires_at: 0,
            api_root: api_root.map(|root| root.to_string()),
            client_token: None,
            offline: false,
        }
    }

    #[test]
    fn only_one_card_is_open_at_a_time() {
        let mut state = State::new();
        state.expand("a");
        state.expand("b");
        assert!(!state.is_expanded("a"));
        assert!(state.is_expanded("b"));
        assert_eq!(state.active.as_deref(), Some("b"));
        state.collapse("b");
        assert!(!state.is_expanded("b"));
        assert!(state.active.is_none());
    }

    #[test]
    fn the_missing_texture_notice_only_shows_after_a_silent_load() {
        // 档案读回来了、纹理没烤出来、读档案本身没报错 —— 三者齐了才说。
        assert!(skin_texture_missing(true, false, false));
        // 档案还在路上：说「未能获取」是错的。
        assert!(!skin_texture_missing(false, false, false));
        // 纹理在：没什么可说的。
        assert!(!skin_texture_missing(true, true, false));
        // 读档案失败了：红字已经说过了，不再叠一句浅色的。
        assert!(!skin_texture_missing(true, false, true));
    }

    #[test]
    fn the_cape_notice_shows_when_any_chip_has_no_thumbnail() {
        let mut tex = HashMap::new();
        tex.insert("a".to_string(), egui::TextureId::Managed(1));
        let both = vec![
            ("a".to_string(), "披风 1".to_string(), true, 1.0),
            ("b".to_string(), "披风 2".to_string(), false, 1.0),
        ];
        assert!(cape_art_missing(&both, &tex));
        // 都烤出来了就闭嘴。
        tex.insert("b".to_string(), egui::TextureId::Managed(2));
        assert!(!cape_art_missing(&both, &tex));
        // 一件披风都没有：这句是关于「有格子却没图」的，不该出现。
        assert!(!cape_art_missing(&[], &tex));
    }

    #[test]
    fn an_offline_name_has_no_material_to_change() {
        let mut offline = account("offline", None);
        offline.offline = true;
        assert!(not_editable(&offline).is_some());
        // 正版账号能改，这是这张卡片存在的理由。
        assert!(not_editable(&account("official", None)).is_none());
    }

    #[test]
    fn a_third_party_account_is_left_alone() {
        let mut state = State::new();
        // 皮肤站的端点不一样，这里不该去敲网络，只留一句话。
        state.ensure(&account("skin-station", Some("https://example.invalid")));
        assert!(!state.busy());
        let room = state.room_ref("skin-station").expect("room exists");
        assert!(room.wardrobe.is_none());
        // 不是错误，只是一句「这里不代办」。
        assert!(room.error.is_none());
        assert!(room.note.is_some());
    }

    #[test]
    fn an_editor_belongs_to_one_account() {
        // 编辑行挂在「账号 + 模板」上：A 号在改，B 号的卡片不该跟着冒出来。
        let mut state = State::new();
        state.editing = Some(Editor {
            uuid: "first".to_string(),
            id: "id-1".to_string(),
            name: "旧名字".to_string(),
            variant: Variant::Classic,
            png: None,
            tex: None,
            focus: true,
        });
        let (owner, id) = state.editing().expect("应当正在编辑");
        assert_eq!(owner, "first");
        assert_eq!(id, "id-1");
        state.cancel_edit();
        assert!(state.editing().is_none());
    }

    #[test]
    fn editing_a_template_that_is_not_there_does_nothing() {
        let mut state = State::new();
        state.begin_edit("first", "nope");
        assert!(state.editing().is_none());
        // 没有草稿时点「保存」也不该报错：那一帧编辑行本来就没画出来。
        assert_eq!(state.commit_edit().unwrap(), "");
    }

    #[test]
    fn a_removed_account_takes_its_room_with_it() {
        let mut state = State::new();
        state.expand("gone");
        assert!(state.is_expanded("gone"));
        state.forget("gone");
        assert!(state.room_ref("gone").is_none());
        assert!(state.active.is_none());
    }

    #[test]
    fn a_legacy_skin_is_wider_than_it_is_tall() {
        // 64×32 的老皮肤是横条：预览要按 2:1 缩，不能拉成正方形。
        let mut state = State::new();
        let room = state.room("legacy");
        room.skin = Some((64, 32, vec![0u8; 64 * 32 * 4]));
        assert!((state.skin_aspect("legacy") - 2.0).abs() < f32::EPSILON);
        // 没图的时候按正方形来，占位块不会被压扁
        assert!((state.skin_aspect("nobody") - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn only_the_border_says_which_card_is_selected() {
        // 选中的卡边框是实色、比普通描边厚；没选中的就是普通描边。
        let picked = card_border(true, false);
        assert_eq!(picked.color, theme::accent_fill());
        assert!(picked.width > 1.0);
        let plain = card_border(false, false);
        assert_eq!(plain.color, theme::BORDER);
        assert_eq!(plain.width, 1.0);
        // 只展开没选中：介于两者之间。
        let opened = card_border(false, true).color;
        assert_ne!(opened, theme::BORDER);
        assert_ne!(opened, theme::accent_fill());
    }


    #[test]
    fn the_library_grid_keeps_every_chip_inside_the_row() {
        // 皮肤库格子跟披风格子共用一套尺寸：名字折两行、模型缀在下面，
        // 高度必须和披风格一致，否则「披风」和「皮肤库」两块的行高会打架。
        assert_eq!(chip_size().y, INNER * 2.0 + THUMB_H + NAME_GAP + NAME_H);

        let ctx = egui::Context::default();
        let mut state = State::default();
        let items = vec![
            ("a".to_string(), "默认皮肤".to_string(), Variant::Classic),
            ("b".to_string(), "一个特别特别长的皮肤名字".to_string(), Variant::Slim),
        ];
        let tex = HashMap::new();
        let mut action = None;
        let mut row_rects: Vec<egui::Rect> = Vec::new();
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(420.0, 400.0),
                )),
                ..Default::default()
            },
            |ui| {
                ui.set_width(360.0);
                let before = ui.cursor().top();
                library_section(
                    ui,
                    &mut state,
                    "test-account",
                    Shelf {
                        items: &items,
                        tex: &tex,
                        error: None,
                        enabled: true,
                    },
                    &mut action,
                );
                row_rects.push(egui::Rect::from_min_max(
                    egui::pos2(0.0, before),
                    egui::pos2(360.0, ui.cursor().top()),
                ));
            },
        );
        out.textures_delta.clear();

        // 两块内容都得排出来：标题行 + 格子行 + 间距。
        let block = row_rects[0];
        assert!(block.height() > chip_size().y, "皮肤库整块应当高过一格：{block:?}");
        // 长名字不许把格子撑宽：一格宽度是常量。
        assert_eq!(chip_size().x, CHIP_W);
        // 没点也没悬停，不该冒任何动作。
        assert!(action.is_none());
    }
    #[test]
    fn the_card_border_never_nudges_the_contents() {
        // 选中卡的描边 1.6，普通卡 1.0。要是把描边交给 Frame，它的宽度会被
        // 算进 total_margin 再从布局里扣掉，内容起点每边就差 0.6px，
        // 两张卡一上一下摆着能明显看出来错位。
        let ctx = egui::Context::default();
        let content_min = |selected: bool| {
            let mut min = egui::Pos2::ZERO;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(400.0, 400.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    let card = card_frame().show(ui, |ui| {
                        min = ui.max_rect().min;
                    });
                    // 跟 card() 里一样，边框在 Frame 之外自己画。
                    ui.painter().rect_stroke(
                        card.response.rect,
                        egui::CornerRadius::same(CARD_RADIUS),
                        card_border(selected, false),
                        egui::StrokeKind::Inside,
                    );
                },
            );
            // 不落地贴图，否则 egui 会在 drop 时抱怨有未应用的 delta。
            out.textures_delta.clear();
            min
        };

        assert_eq!(content_min(true), content_min(false));
    }

    #[test]
    fn a_skin_station_card_keeps_only_its_buttons() {
        let mut row = Row {
            uuid: "u",
            name: "Tester",
            kind: "第三方账户",
            selected: true,
            can_refresh: true,
            refreshing: false,
            editable: false,
            skin: None,
            offline: false,
        };
        assert!(is_skin_station(&row));
        // 离线名字也改不了材质，但它有本地那张默认皮肤要摆出来。
        row.offline = true;
        assert!(!is_skin_station(&row));
        // 正版账号走完整正文。
        row.offline = false;
        row.editable = true;
        assert!(!is_skin_station(&row));
    }

    #[test]
    fn only_a_loading_wardrobe_hides_the_body() {
        let mut row = Row {
            uuid: "u",
            name: "Tester",
            kind: "微软账户",
            selected: true,
            can_refresh: true,
            refreshing: false,
            editable: true,
            skin: None,
            offline: false,
        };
        assert!(waits_for_wardrobe(&row, true));
        assert!(!waits_for_wardrobe(&row, false));
        // 皮肤站账号：卡片里只留一句话，没有可等的东西。
        row.editable = false;
        assert!(!waits_for_wardrobe(&row, true));
    }

    #[test]
    fn a_loaded_skin_gets_no_outline_around_it() {
        // 灰底留着（它把预览位和白色卡片分开），去掉的是图外面那圈深色细线：
        // 展开图是整块像素画，套一圈线看着像相框。数形状：有图那一帧是
        // 底色 + 图两个，没有图才多出描边和那个字母。
        let ctx = egui::Context::default();
        let shapes = |tex: Option<egui::TextureId>| {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(400.0, 400.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    let (rect, _) =
                        ui.allocate_exact_size(skin_preview_size(), Sense::hover());
                    skin_preview(ui.painter(), rect, tex, "Tester", 1.0);
                },
            );
            out.textures_delta.clear();
            out.shapes
                .iter()
                .filter(|s| !matches!(s.shape, egui::Shape::Noop))
                .count()
        };
        // 没有图：底色 + 描边 + 那个字母，三样都在。
        assert!(shapes(None) >= 3);
        // 有图：灰底 + 图。不多不少，正好没有那圈线。
        assert_eq!(shapes(Some(egui::TextureId::Managed(0))), 2);
    }

    #[test]
    fn cape_rows_reach_the_right_edge() {
        // 满行时最后一件的右边缘必须压着内容区右边：cols 件 + (cols-1) 个格缝
        // 正好等于整块宽度，差一点都不行。
        for width in [420.0_f32, 640.0, 840.0, 1120.0] {
            let (cols, gap) = cape_columns(width);
            assert!(cols >= 1);
            let span = cols as f32 * CHIP_W + (cols - 1) as f32 * gap;
            assert!((span - width).abs() < 0.5, "{width} 宽时排出来 {span}");
        }
        // 太窄就一件一行，别硬塞。
        assert_eq!(cape_columns(CHIP_W).0, 1);
    }

    #[test]
    fn a_cape_card_is_a_tall_narrow_box() {
        // 名字挪到图下面之后，格子高度大于宽度，一排能放五六件。
        let size = chip_size();
        assert!(size.y > size.x, "{size:?}");
        assert_eq!(size.x, CHIP_W);
        assert_eq!(
            size.y,
            INNER * 2.0 + THUMB_H + NAME_GAP + NAME_H
        );
        // 缩略图宽度跟着后背的宽高比走，但不会细成一条线。
        assert!(thumb_width(10.0 / 16.0) >= 26.0);
        assert!(thumb_width(2.0) <= 46.0);
    }

    #[test]
    fn the_official_cape_gives_up_its_back_panel() {
        // 64×32 的展开图，按坐标切出 (1,1)-(11,17) 那块。
        let raw: Vec<u8> = (0..64 * 32).flat_map(|_| [255u8, 0, 0, 255]).collect();
        let image = aicraft_core::png::Image {
            width: 64,
            height: 32,
            rgba: raw,
        };
        let (width, height, rgba) = official_back(&image).expect("a 64x32 cape has a back panel");
        assert_eq!((width, height), (10, 16));
        assert_eq!(rgba.len(), 10 * 16 * 4);
        // 太小的图不认这套坐标，交给猜的那条路。
        let small = aicraft_core::png::Image {
            width: 8,
            height: 16,
            rgba: vec![255; 8 * 16 * 4],
        };
        assert!(official_back(&small).is_none());
    }

    #[test]
    fn the_back_piece_is_the_tall_left_half() {
        // 64×32 的展开图，切到不透明边界后是 20×16（后背 + 里面并排），
        // 只留下左边那块 10×16。
        let (width, height, rgba) = keep_the_back((20, 16, vec![255; 20 * 16 * 4])).unwrap();
        assert_eq!((width, height), (10, 16));
        assert_eq!(rgba.len(), 10 * 16 * 4);
        // 本来就比宽度高的图（只有一块后背）原样留着。
        let (width, height, _) = keep_the_back((8, 16, vec![255; 8 * 16 * 4])).unwrap();
        assert_eq!((width, height), (8, 16));
    }

    #[test]
    fn the_switch_starts_on_the_worn_variant() {
        let mut room = Room::default();
        assert_eq!(room.variant, Variant::Classic);
        // put 之后单选框跟着身上的皮肤走，这是「换完再点错」的防线。
        let snapshot = Snapshot {
            wardrobe: Wardrobe {
                name: "Tester".to_string(),
                uuid: "u".to_string(),
                skins: vec![skinservice::Skin {
                    id: "s".to_string(),
                    active: true,
                    url: String::new(),
                    variant: Some(Variant::Slim),
                }],
                capes: Vec::new(),
            },
            skin: None,
            raw: None,
            capes: Vec::new(),
        };
        room.put(snapshot);
        assert_eq!(room.variant, Variant::Slim);
        assert!(!room.loading);
    }

    #[test]
    fn the_arrow_turns_over_as_the_panel_opens() {
        // 关着：尖端在下、两端在上，箭头朝下。
        let (tip, base) = chevron_ys(100.0, 3.6, 0.0);
        assert!(tip > base);
        // 开着：翻过来。
        let (tip, base) = chevron_ys(100.0, 3.6, 1.0);
        assert!(tip < base);
        // 动画到一半：两条胳膊收拢到中线上，不是硬跳。
        let (tip, base) = chevron_ys(100.0, 3.6, 0.5);
        assert!((tip - 100.0).abs() < 0.001 && (base - 100.0).abs() < 0.001);
        // 越界的 openness 夹在 0..1，不会翻过头。
        let (tip, _) = chevron_ys(100.0, 3.6, 5.0);
        assert!((tip - (100.0 - 3.6 * 0.55)).abs() < 0.01);
    }

    #[test]
    fn the_blank_part_of_a_card_is_the_launch_button() {
        // 头部大片：换账号。
        assert!(matches!(
            header_action(true, false, false, false),
            Some(Action::Use)
        ));
        // 已经是当前账号：再点一下不做事，免得列表顺序被手滑搅乱。
        assert!(header_action(true, false, true, false).is_none());
        // 空白处和箭头同时点到（理论上不会），箭头优先。
        assert!(matches!(
            header_action(true, true, true, false),
            Some(Action::Toggle)
        ));
    }

    #[test]
    fn a_refreshing_button_says_so_and_is_not_clickable_again() {
        // 字要换：光把按钮变灰，玩家看不出「按到了没有」。
        assert_eq!(refresh_label(true), "刷新中…");
        assert_eq!(refresh_label(false), "刷新登录状态");
        // 长度只差半颗字，同一行右边那颗「从本机移除」不会跟着横跳。
        let grew = refresh_label(true).chars().count() as i32
            - refresh_label(false).chars().count() as i32;
        assert!(grew.abs() <= 3, "刷新中那几个字把按钮撑宽了 {} 个字符", grew);
        // 收起状态下头部那枚小圈要占位：不占位时会跟名字的最后几个字压在一起。
        assert!(header_mark_width(true) > header_mark_width(false));
    }

    #[test]
    fn an_expired_token_points_at_the_button_that_can_fix_it() {
        // 过期时那颗按钮改口叫「重新登录」：它做的事也从「顺手续一下」
        // 变成了「续完再重读」，名字得跟上。
        assert_eq!(login_label(false, true, true), "重新登录");
        assert_eq!(login_label(false, false, true), "重试");
        assert_eq!(login_label(false, false, false), "刷新登录状态");
        // 正在跑的时候还是同一句进行时，不跟着状态换字。
        assert_eq!(login_label(true, true, true), refresh_label(true));
        assert_eq!(login_label(true, false, false), refresh_label(true));
        // 「重新登录」不能比平时那颗更宽：同一行右边还站着「从本机移除」。
        let grew = login_label(false, true, true).chars().count() as i32
            - refresh_label(false).chars().count() as i32;
        assert!(grew <= 0, "过期时那颗按钮反而变宽了 {} 个字符", grew);
    }

    #[test]
    fn the_arrow_is_the_only_way_in() {
        assert!(matches!(
            header_action(false, true, false, false),
            Some(Action::Toggle)
        ));
        // 点在两片之间或者卡片正文上：什么都不做。
        assert!(header_action(false, false, false, false).is_none());
        // 有请求在飞的时候整张卡都不接手势。
        assert!(header_action(true, true, false, true).is_none());
        assert!(header_action(true, false, false, true).is_none());
    }

    fn cape(id: &str, alias: Option<&str>, active: bool) -> Cape {
        Cape {
            id: id.to_string(),
            active,
            url: format!("http://textures.minecraft.net/texture/{id}"),
            alias: alias.map(|text| text.to_string()),
        }
    }

    #[test]
    fn every_listed_cape_alias_gets_its_chinese_name() {
        // 表里每一行都要能查到，且查出来就是右边那个中文名。
        for (alias, chinese) in CAPE_NAMES {
            assert_eq!(translate_cape_alias(alias), Some(*chinese), "{alias}");
            assert_eq!(cape_label(Some(alias), 7), *chinese, "{alias}");
        }
        // 本次需求的起点：测试夹具里的两件常见披风。
        assert_eq!(cape_label(Some("Migrator"), 0), "迁移者披风");
        assert_eq!(cape_label(Some("Minecon2012"), 1), "MINECON 2012参与者披风");
    }

    #[test]
    fn cape_aliases_are_matched_regardless_of_case_and_spacing() {
        // 首尾空白、大小写、空格 / 连字符 / 下划线、撇号的有无都不影响命中。
        let cases = [
            ("  mIgRaToR\t", "迁移者披风"),
            ("Minecon 2012", "MINECON 2012参与者披风"),
            ("MINECON_2012", "MINECON 2012参与者披风"),
            ("minecon-2012", "MINECON 2012参与者披风"),
            ("CherryBlossom", "樱花披风"),
            ("  cherry-blossom  ", "樱花披风"),
            ("Founders", "创始人披风"),
            (" FOUNDER\u{2019}S ", "创始人披风"),
            ("founder's", "创始人披风"),
            ("Follower's", "追随者披风"),
            ("followers", "追随者披风"),
            ("15th-anniversary", "15周年纪念披风"),
            ("purple heart", "紫色心形披风"),
            ("mojang-new", "Mojang Studios披风"),
            ("translator chinese", "Crowdin中文翻译者披风"),
            ("MinecraftExperience", "Minecraft Experience披风"),
            ("mojang-old", "旧版Mojang披风"),
            ("minecraft experience", "Minecraft Experience披风"),
            ("DANNYBSTYLE", "dB披风"),
            ("CheapSh0t", "cheapsh0t的披风"),
            ("julian clark", "雪人披风"),
        ];
        for (alias, chinese) in cases {
            assert_eq!(translate_cape_alias(alias), Some(chinese), "{alias}");
        }
        // 上述写法作为一个整体进预览时，给出的名字同样是中文。
        assert_eq!(
            cape_label(Some("  Minecon 2012 "), 3),
            "MINECON 2012参与者披风"
        );
        assert_eq!(cape_label(Some("CHERRY BLOSSOM"), 3), "樱花披风");
        assert_eq!(cape_label(Some("15th anniversary"), 3), "15周年纪念披风");
        assert_eq!(cape_label(Some("15th"), 3), "15周年纪念披风");
        assert_eq!(cape_label(Some("mcc 15th year"), 3), "MCC 15周年披风");
    }

    #[test]
    fn the_cape_name_table_has_no_ambiguous_keys() {
        // 规范化会把空格和标点抹掉，两条不同的别名不能因此撞到同一个键上。
        let mut keys: Vec<String> = CAPE_NAMES
            .iter()
            .map(|(alias, _)| normalize_cape_alias(alias))
            .collect();
        assert!(keys.iter().all(|key| !key.is_empty()));
        let total = keys.len();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), total, "规范化后有别名撞键");
    }

    #[test]
    fn an_unknown_alias_is_shown_as_given_but_trimmed() {
        // 没收录的别名原样保留（只去首尾空白），不丢成空白，也不拿 id 顶替。
        assert_eq!(translate_cape_alias("Brand New Cape"), None);
        assert_eq!(cape_label(Some("  Brand New Cape  "), 4), "Brand New Cape");
        // 只剩标点的别名规范化后是空键：原样显示，不误命中、不崩、不换成 id。
        assert_eq!(translate_cape_alias("???"), None);
        assert_eq!(cape_label(Some("???"), 0), "???");
    }

    #[test]
    fn a_missing_or_blank_alias_falls_back_to_its_number() {
        // 缺失（None）与空 / 纯空白都走「披风 N」，N 是它在清单里的位次（从 1 起）。
        assert_eq!(cape_label(None, 0), "披风 1");
        assert_eq!(cape_label(Some(""), 1), "披风 2");
        assert_eq!(cape_label(Some("   \t\n "), 2), "披风 3");
        assert_eq!(cape_label(Some(" \u{3000} "), 9), "披风 10");
    }

    #[test]
    fn the_preview_shows_chinese_names_while_keeping_the_original_ids() {
        // 预览格子这一层：label 走翻译与兜底，id 始终是接口给的原始 capeId。
        let capes = vec![
            cape("6b7c1a2d-migrator", Some("  Migrator  "), false),
            cape("9f0e2b3c-cape-2", Some("minecon 2012"), true),
            cape("d41d8cd9-cape-3", Some("CherryBlossom"), false),
            cape("new-cape-uuid-4", Some("Brand New Cape"), false),
            cape("no-alias-uuid-5", None, false),
            cape("blank-alias-uuid-6", Some("   "), false),
        ];
        let arts = cape_arts(&capes, |_| None);
        let labels: Vec<&str> = arts.iter().map(|art| art.label.as_str()).collect();
        assert_eq!(
            labels,
            vec![
                "迁移者披风",
                "MINECON 2012参与者披风",
                "樱花披风",
                "Brand New Cape",
                "披风 5",
                "披风 6",
            ]
        );
        let ids: Vec<&str> = arts.iter().map(|art| art.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "6b7c1a2d-migrator",
                "9f0e2b3c-cape-2",
                "d41d8cd9-cape-3",
                "new-cape-uuid-4",
                "no-alias-uuid-5",
                "blank-alias-uuid-6",
            ]
        );
        // 每一格的名字都不能等于它的 id：译名和「披风 N」只属于显示层。
        for art in &arts {
            assert_ne!(art.label, art.id);
        }
        // 是否穿着、有没有图都照旧：取图闭包给 None，就都没有缩略图。
        assert!(arts[1].active && !arts[0].active);
        assert!(arts.iter().all(|art| art.pixels.is_none()));
    }

    #[test]
    fn reviewed_wiki_names_cover_the_corrected_and_added_capes() {
        // 按 zh.minecraft.wiki（zh-cn）2026-12-19 核对的译名：先钉住这次改过的
        // 几件——五届 MINECON 参与者披风、Minecraft Experience 与旧版 Mojang。
        let corrected = [
            ("Minecon2011", "MINECON 2011参与者披风"),
            ("Minecon2012", "MINECON 2012参与者披风"),
            ("Minecon2013", "MINECON 2013参与者披风"),
            ("Minecon2015", "MINECON 2015参与者披风"),
            ("Minecon2016", "MINECON 2016参与者披风"),
            ("Minecraft Experience", "Minecraft Experience披风"),
            ("Mojang-old", "旧版Mojang披风"),
        ];
        // 以及补齐的 14 个别名，逐条给出应有的中文名。
        let added = [
            ("Twisted", "扭曲披风"),
            ("Hero", "英雄披风"),
            ("Aurora", "极光披风"),
            ("Snow Golem", "雪傀儡披风"),
            ("MillionthSale", "一百万披风"),
            ("dannyBstyle", "dB披风"),
            ("cheapsh0t", "cheapsh0t的披风"),
            ("JulianClark", "雪人披风"),
            ("Valentine", "情人节披风"),
            ("MrMessiah", "黑桃披风"),
            ("Turtle", "海龟披风"),
            ("Birthday", "生日披风"),
            ("Prismarine", "海晶石披风"),
            ("Oxeye", "Oxeye披风"),
        ];
        for &(alias, chinese) in corrected.iter().chain(added.iter()) {
            assert_eq!(translate_cape_alias(alias), Some(chinese), "{alias}");
            assert_eq!(cape_label(Some(alias), 0), chinese, "{alias}");
            assert!(CAPE_NAMES.contains(&(alias, chinese)), "{alias} 不在表里");
        }
        // 48 条是 Wiki 列出的真实接口别名，只有末尾的 `15th` 是不在 Wiki 里的简写变体。
        let wiki_aliases = CAPE_NAMES
            .iter()
            .filter(|(alias, _)| *alias != "15th")
            .count();
        assert_eq!(wiki_aliases, 48);
        assert_eq!(CAPE_NAMES.len(), 49);
        assert_eq!(translate_cape_alias("15th"), Some("15周年纪念披风"));
    }
}
