//! 本地皮肤库：把常用的几张皮肤贴图连同手臂粗细存在本机。
//!
//! 存的是「原样的 PNG 字节」，不是解码后的像素：上传接口要的是一整张图，
//! 重新编码一遍既多一层出错的地方，也会把玩家图里那些附加块洗掉。
//!
//! 目录（`accounts_dir()/skinlib/<账号>/`）—— 和账号数据挤在同一个文件夹里：
//!
//! - `<id>.png`    贴图本体
//! - `index.json`  顺序、名字、模型、保存时间
//!
//! 库是账号的附属物，所以跟着账号数据走，不跟 `data_dir()`（exe 旁边那个便携
//! 文件夹）走。放在便携目录里会出岔子：删掉账号、换台机器、或者只是把便携
//! 文件夹挪个位置，账号数据和皮肤库就分了家 —— 一边还在，另一边成了没人认领
//! 的贴图。老位置上的那份由 [`open_for`] 在第一次打开库时搬过来，账号被删掉
//! 时由 [`purge`] 连同整架贴图一起收走。
//!
//! **一个账号一个库**：皮肤是跟着账号走的，两个账号共用一个库会让人分不清
//! 「这条是给谁的」—— 大号存了张细手臂，小号换上去才发现模型不对。
//! 所以路径里带账号，界面切账号就等于换库。
//!
//! id 由「贴图内容的 SHA-256 前 16 位 + 模型」拼成：同一张图配经典手臂与
//! 细手臂，在原版眼里是两张不同的皮肤，所以是两条模板；而同一张图同一个
//! 模型反复保存只会更新那一条，不会越存越多。
//!
//! 读索引失败不算致命：库空着照样能存新的，只是这一次读不到旧的。

use std::path::{Path, PathBuf};

use crate::json::{self, Json};
use crate::skinservice::{self, Variant};

/// 某个账号的库目录。
///
/// 账号 id 是 UUID，正常就是一串十六进制加连字符；万一碰上别的形状（第三方
/// 登录回来的怪 id），换成哈希兜底 —— 名字里带 `/` 或者 `..` 会跑出 skinlib 目录。
pub fn dir_for(data_dir: &Path, account: &str) -> PathBuf {
    data_dir.join("skinlib").join(account_dir(account))
}

/// 账号 id 落到目录名上的那一段。
fn account_dir(account: &str) -> String {
    let plain = !account.is_empty()
        && account
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_');
    if plain {
        account.to_ascii_lowercase()
    } else {
        format!("x-{}", &crate::sha256::sha256_hex(account.as_bytes())[..16])
    }
}

/// 打开某个账号的库，顺手把老位置上的那份搬过来。
///
/// 界面只调这一个入口：库在哪、要不要迁移，都不该由 UI 操心。
///
/// 老位置是 `data_dir()`，新位置是 `accounts_dir()`。两者相同时（账号目录
/// 被策略锁死、退回便携目录那种情况）什么都不用搬。
pub fn open_for(account: &str) -> Library {
    let root = crate::settings::accounts_dir();
    let old = crate::settings::data_dir();
    if old != root {
        migrate_account(&old, &root, account);
    }
    let mut library = Library::open(dir_for(&root, account));
    // 老版本还把所有人的模板堆在一起（`skinlib/index.json`），没记是谁存的。
    // 第一个打开账户页的账号把它收下，之后就是各管各的。两处都看一眼：
    // 新根上万一还有没搬走的，老根上那份也可能还没被收。
    library.adopt_legacy(&root.join("skinlib"));
    if old != root {
        library.adopt_legacy(&old.join("skinlib"));
    }
    library
}

/// 把老位置上某个账号的库搬到新位置。归还是否真的搬过。
///
/// `old_data_dir` 与 `new_data_dir` 都是「skinlib 的父目录」。目标已经存在就
/// 什么都不做：新位置上那份才是现在在用的，不能被老的盖掉。
///
/// 搬（rename）而不是复制：两份都留着，下次又会有人往永远读不到的那份里存。
/// 跨盘 rename 会失败（便携目录在 U 盘、账号在 `%APPDATA%` 正是这种情况），
/// 那时退回「整个目录逐文件复制，全成功才删源」。
pub fn migrate_account(old_data_dir: &Path, new_data_dir: &Path, account: &str) -> bool {
    let from = dir_for(old_data_dir, account);
    let to = dir_for(new_data_dir, account);
    if from == to || !from.is_dir() || to.exists() {
        return false;
    }
    if std::fs::rename(&from, &to).is_ok() {
        return true;
    }
    if !copy_dir(&from, &to) {
        // 半截的新目录比没有更糟：下次会把半截当成「已经有了」。
        let _ = std::fs::remove_dir_all(&to);
        return false;
    }
    // 复制成功才删源：中途断电也只会是「两边都有」，不会「两边都没有」。
    let _ = std::fs::remove_dir_all(&from);
    true
}

/// 整目录照搬（跨卷搬家的退路）。
fn copy_dir(from: &Path, to: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(from) else {
        return false;
    };
    if std::fs::create_dir_all(to).is_err() {
        return false;
    }
    for entry in entries.flatten() {
        let src = entry.path();
        let Ok(name) = entry.file_name().into_string() else {
            return false;
        };
        let dst = to.join(name);
        let ok = if src.is_dir() {
            copy_dir(&src, &dst)
        } else {
            std::fs::copy(&src, &dst).is_ok()
        };
        if !ok {
            return false;
        }
    }
    true
}

/// 删掉某个账号的整个库：目录、贴图、索引，一起。
///
/// 账号被移除时调它 —— 库是账号的附属物，账号没了它就是一架点不到的贴图。
/// 目录本来就不存在算成功：调用方要的是「删完就别再有」，不是「删过一次」。
pub fn purge_account(data_dir: &Path, account: &str) -> Result<(), String> {
    let dir = dir_for(data_dir, account);
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("无法删除皮肤库：{}", e)),
    }
}

/// 按真实位置删掉某个账号的库。
///
/// 两处都删：现在的位置，以及 `data_dir()` 那个老位置。账号可能从没打开过账户
/// 页 —— 那样库还躺在老根上没搬过来，只删新位置等于没删。
pub fn purge(account: &str) -> Result<(), String> {
    let root = crate::settings::accounts_dir();
    let old = crate::settings::data_dir();
    let first = purge_account(&root, account);
    if old != root {
        purge_account(&old, account)?;
    }
    first
}

/// 旧库被收下的标记文件，放在旧库目录里。
const LEGACY_TAKEN: &str = "legacy-taken";

/// 名字最长多少个字符。界面上一格放不下更多，存进索引也没意义。
pub const NAME_MAX: usize = 24;

/// 一条皮肤模板。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    /// 贴图内容 + 模型算出来的稳定标识。
    pub id: String,
    /// 给人看的名字；同一张图同模型再存一次会保留旧名字，除非这次给了新的。
    pub name: String,
    pub variant: Variant,
    /// 保存时间（Unix 秒）。重新保存会刷新它。
    pub saved_at: u64,
}

/// 一个本地皮肤库。
pub struct Library {
    dir: PathBuf,
    items: Vec<Template>,
    /// 上一次读索引失败的原因。界面照常显示空库，只是把这句话摆在旁边。
    pub error: Option<String>,
}

impl Library {
    /// 打开（或第一次创建）某个目录下的库。
    pub fn open(dir: impl Into<PathBuf>) -> Library {
        let dir = dir.into();
        let (items, error) = read_index(&dir);
        Library { dir, items, error }
    }

    /// 把老版本那份「所有账号共用一个」的库搬进来。
    ///
    /// 0.2.0 之前 `skinlib` 直接躺在 data_dir 下，谁点开账户页都能看见别人存的
    /// 皮肤。现在改成一人一库：**第一个**打开账户页的账号把旧库整份收下 ——
    /// 旧库没记是谁存的，只能这么猜；之后打开的账号从空库起步。
    ///
    /// 搬完在旧目录里留一个 `legacy-taken` 标记，免得第二个账号再收一遍。
    ///
    /// 不能把旧目录改名走：账号目录就挂在它下面（`skinlib/<账号>/`），
    /// 把父目录挪走等于把刚搬进来的东西一起挪没了。
    pub fn adopt_legacy(&mut self, legacy: &Path) -> bool {
        if !self.items.is_empty() || legacy.join(LEGACY_TAKEN).exists() {
            return false;
        }
        let (items, _) = read_index(legacy);
        if items.is_empty() || std::fs::create_dir_all(&self.dir).is_err() {
            return false;
        }
        let mut kept = Vec::new();
        for item in items {
            let from = legacy.join(format!("{}.png", item.id));
            let to = self.png_path(&item.id);
            if !from.is_file() || std::fs::copy(&from, &to).is_err() {
                continue;
            }
            kept.push(item);
        }
        if kept.is_empty() {
            return false;
        }
        self.items = kept;
        if self.persist().is_err() {
            self.items.clear();
            return false;
        }
        // 标记写不下去也不要紧：最坏是下一个账号又收一遍，不会丢东西。
        let _ = std::fs::write(legacy.join(LEGACY_TAKEN), b"1");
        true
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn items(&self) -> &[Template] {
        &self.items
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn get(&self, id: &str) -> Option<&Template> {
        self.items.iter().find(|item| item.id == id)
    }

    /// 某条模板的贴图路径。
    pub fn png_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{}.png", id))
    }

    /// 读出某条模板的贴图。文件没了就当这条不存在。
    pub fn read_png(&self, id: &str) -> Option<Vec<u8>> {
        self.get(id)?;
        std::fs::read(self.png_path(id)).ok()
    }

    /// 存一条模板。返回它的 id。
    ///
    /// 贴图先过一遍官方那套尺寸检查：存进库里的每一张，将来都要能原样传上去，
    /// 与其等到玩家点「换上」才被服务端拒掉，不如现在就说不。
    pub fn save(
        &mut self,
        png_bytes: &[u8],
        variant: Variant,
        name: Option<&str>,
    ) -> Result<String, String> {
        skinservice::check_skin_png(png_bytes)?;
        let id = template_id(png_bytes, variant);
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| format!("无法创建皮肤库目录：{}", e))?;
        let path = self.png_path(&id);
        std::fs::write(&path, png_bytes)
            .map_err(|e| format!("无法保存该贴图：{}", e))?;

        let now = unix_now();
        let given = name.map(clean_name).filter(|text| !text.is_empty());
        let existing = self.items.iter().position(|item| item.id == id);
        let before = self.items.clone();
        match existing {
            Some(index) => {
                let item = &mut self.items[index];
                // 没给新名字就留着旧的：玩家只是想刷新一下贴图，不是想改名。
                if let Some(text) = given {
                    item.name = text;
                }
                item.saved_at = now;
            }
            None => {
                let name = given.unwrap_or_else(|| format!("皮肤 {}", self.items.len() + 1));
                self.items.push(Template {
                    id: id.clone(),
                    name,
                    variant,
                    saved_at: now,
                });
            }
        }
        if let Err(e) = self.persist() {
            // 索引没写成，库里就不该多出这一条：贴图和内存都退回去。
            self.items = before;
            let _ = std::fs::remove_file(&path);
            return Err(e);
        }
        self.error = None;
        Ok(id)
    }

    /// 把某一条整个换掉：贴图、模型、名字一起写回去。返回它的新 id。
    ///
    /// 换了贴图或模型，id 就跟着变（id 是「图 + 模型」算出来的）。这里先把
    /// 新的一条写进去，再把旧的收掉：中途失败时旧的那条还在，玩家不会丢东西。
    /// 名字没给就沿用旧的。
    pub fn replace(
        &mut self,
        id: &str,
        png_bytes: &[u8],
        variant: Variant,
        name: Option<&str>,
    ) -> Result<String, String> {
        let Some(old) = self.get(id).cloned() else {
            return Err("该模板已不在库中".to_string());
        };
        let name = name
            .map(clean_name)
            .filter(|text| !text.is_empty())
            .unwrap_or(old.name);
        let before = self.items.clone();
        let new_id = self.save(png_bytes, variant, Some(&name))?;
        // 同图同模型：save 只是刷新了那一条，旧 id 就是新 id，没有要收的。
        if new_id == id {
            return Ok(new_id);
        }
        self.items.retain(|item| item.id != id);
        if let Err(e) = self.persist() {
            self.items = before;
            return Err(e);
        }
        let _ = std::fs::remove_file(self.png_path(id));
        Ok(new_id)
    }

    /// 给某一条改名。名字清空就当没改。
    pub fn rename(&mut self, id: &str, name: &str) -> Result<(), String> {
        let name = clean_name(name);
        if name.is_empty() {
            return Ok(());
        }
        let Some(item) = self.items.iter_mut().find(|item| item.id == id) else {
            return Err("该模板已不在库中".to_string());
        };
        if item.name == name {
            return Ok(());
        }
        let before = item.name.clone();
        item.name = name;
        if let Err(e) = self.persist() {
            if let Some(item) = self.items.iter_mut().find(|item| item.id == id) {
                item.name = before;
            }
            return Err(e);
        }
        Ok(())
    }

    /// 从库里删掉一条，连同那张贴图。
    pub fn remove(&mut self, id: &str) -> Result<(), String> {
        let Some(index) = self.items.iter().position(|item| item.id == id) else {
            return Ok(());
        };
        let before = self.items.clone();
        self.items.remove(index);
        if let Err(e) = self.persist() {
            self.items = before;
            return Err(e);
        }
        // 索引先落地再删图：反过来一旦索引写失败，库就指着一条空记录。
        let _ = std::fs::remove_file(self.png_path(id));
        Ok(())
    }

    fn persist(&self) -> Result<(), String> {
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| format!("无法创建皮肤库目录：{}", e))?;
        let items = self
            .items
            .iter()
            .map(|item| {
                Json::Object(vec![
                    ("id".to_string(), Json::Str(item.id.clone())),
                    ("name".to_string(), Json::Str(item.name.clone())),
                    (
                        "variant".to_string(),
                        Json::Str(item.variant.as_str().to_string()),
                    ),
                    ("saved_at".to_string(), Json::Number(item.saved_at as f64)),
                ])
            })
            .collect();
        let root = Json::Object(vec![
            ("version".to_string(), Json::Number(1.0)),
            ("items".to_string(), Json::Array(items)),
        ]);
        let path = self.dir.join("index.json");
        // 先写临时文件再换名：写到一半断电，索引不会变成半截 JSON。
        let temp = self.dir.join("index.json.tmp");
        std::fs::write(&temp, json::write(&root))
            .map_err(|e| format!("无法写入皮肤库索引：{}", e))?;
        std::fs::rename(&temp, &path).map_err(|e| {
            let _ = std::fs::remove_file(&temp);
            format!("无法写入皮肤库索引：{}", e)
        })
    }
}

/// 一条模板的 id：贴图内容 + 模型。
pub fn template_id(png_bytes: &[u8], variant: Variant) -> String {
    let hash = crate::sha256::sha256_hex(png_bytes);
    format!("{}-{}", &hash[..16], variant.as_str())
}

/// 把玩家给的名字收一收：去空白、压成一行、截断到 NAME_MAX。
pub fn clean_name(text: &str) -> String {
    let flat: String = text
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let trimmed = flat.trim();
    let mut out: String = trimmed.chars().take(NAME_MAX).collect();
    // 截断后可能留下一个孤零零的空白，再收一次边。
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

fn read_index(dir: &Path) -> (Vec<Template>, Option<String>) {
    let path = dir.join("index.json");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Vec::new(), None),
        Err(e) => return (Vec::new(), Some(format!("无法读取皮肤库索引：{}", e))),
    };
    let root = match json::parse(&text) {
        Ok(root) => root,
        Err(e) => return (Vec::new(), Some(format!("皮肤库索引已损坏：{}", e))),
    };
    let mut items = Vec::new();
    for entry in root.get("items").and_then(Json::as_array).unwrap_or(&[]) {
        let Some(id) = entry.get("id").and_then(Json::as_str) else {
            continue;
        };
        // 贴图被玩家手动删掉了：这条记录也就没意义了，别在界面上留一格空白。
        if !dir.join(format!("{}.png", id)).is_file() {
            continue;
        }
        let variant = entry
            .get("variant")
            .and_then(Json::as_str)
            .and_then(Variant::parse)
            .unwrap_or(Variant::Classic);
        let name = entry
            .get("name")
            .and_then(Json::as_str)
            .map(clean_name)
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| format!("皮肤 {}", items.len() + 1));
        let saved_at = entry
            .get("saved_at")
            .and_then(Json::as_i64)
            .unwrap_or(0)
            .max(0) as u64;
        items.push(Template {
            id: id.to_string(),
            name,
            variant,
            saved_at,
        });
    }
    (items, None)
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::png;

    /// 造一张 64×64 的合法皮肤：整张填一个颜色，好让不同的图有不同的哈希。
    fn skin(red: u8) -> Vec<u8> {
        let mut rgba = Vec::with_capacity(64 * 64 * 4);
        for _ in 0..64 * 64 {
            rgba.extend_from_slice(&[red, 120, 200, 255]);
        }
        encode_png(&rgba, 64, 64)
    }

    fn encode_png(rgba: &[u8], width: usize, height: usize) -> Vec<u8> {
        let mut raw = Vec::with_capacity((width * 4 + 1) * height);
        for y in 0..height {
            raw.push(0);
            raw.extend_from_slice(&rgba[y * width * 4..(y + 1) * width * 4]);
        }
        let mut zlib = vec![0x78, 0x01];
        for (i, chunk) in raw.chunks(65535).enumerate() {
            let last = if (i + 1) * 65535 >= raw.len() { 1u8 } else { 0u8 };
            zlib.push(last);
            let len = chunk.len() as u16;
            zlib.extend_from_slice(&len.to_le_bytes());
            zlib.extend_from_slice(&(!len).to_le_bytes());
            zlib.extend_from_slice(chunk);
        }
        zlib.extend_from_slice(&[0, 0, 0, 0]);

        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&(width as u32).to_be_bytes());
        ihdr.extend_from_slice(&(height as u32).to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        png::push_chunk(&mut out, b"IHDR", &ihdr);
        png::push_chunk(&mut out, b"IDAT", &zlib);
        png::push_chunk(&mut out, b"IEND", &[]);
        out
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("aicraft-skinlib-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn replacing_a_template_keeps_the_name_and_drops_the_old_one() {
        let dir = temp_dir("replace");
        let mut lib = Library::open(&dir);
        let old = lib.save(&skin(10), Variant::Classic, Some("老朋友")).unwrap();

        // 换贴图 + 换模型：id 跟着变，名字留下来，旧的贴图不该再占地方。
        let new = lib
            .replace(&old, &skin(200), Variant::Slim, None)
            .unwrap();
        assert_ne!(new, old);
        assert_eq!(lib.items().len(), 1);
        assert_eq!(lib.get(&new).unwrap().name, "老朋友");
        assert_eq!(lib.get(&new).unwrap().variant, Variant::Slim);
        assert!(lib.get(&old).is_none());
        assert!(!lib.png_path(&old).exists());
        assert!(lib.png_path(&new).is_file());

        // 只改名、图与模型都不动：id 不变，也不该在库里多出一条。
        let same = lib
            .replace(&new, &skin(200), Variant::Slim, Some("新名字"))
            .unwrap();
        assert_eq!(same, new);
        assert_eq!(lib.items().len(), 1);
        assert_eq!(lib.get(&new).unwrap().name, "新名字");
    }

    #[test]
    fn replacing_a_missing_template_says_so() {
        let dir = temp_dir("replace-missing");
        let mut lib = Library::open(&dir);
        let err = lib.replace("nope", &skin(1), Variant::Classic, None).unwrap_err();
        assert!(err.contains("不在库中"));
        assert!(lib.is_empty());
    }

    #[test]
    fn every_account_gets_its_own_shelf() {
        let root = temp_dir("per-account");
        let a = dir_for(&root, "11111111-2222-3333-4444-555555555555");
        let b = dir_for(&root, "99999999-8888-7777-6666-555555555555");
        assert_ne!(a, b);
        assert!(a.starts_with(root.join("skinlib")));
        // 大写 UUID 与小写落在同一个目录：账号 id 不该因为大小写分家。
        assert_eq!(
            a,
            dir_for(&root, "11111111-2222-3333-4444-555555555555".to_uppercase().as_str())
        );
        // 怪 id 不许把目录带出 skinlib：斜杠与点点都要被挡下来。
        let weird = dir_for(&root, "../../etc/passwd");
        assert_eq!(weird.parent(), Some(root.join("skinlib").as_path()));
    }

    #[test]
    fn the_first_account_inherits_the_old_shared_shelf() {
        let root = temp_dir("legacy");
        let legacy = root.join("skinlib");
        let bytes = skin(33);
        let id = {
            let mut old = Library::open(&legacy);
            old.save(&bytes, Variant::Classic, Some("旧库里的那张")).unwrap()
        };

        let mine = dir_for(&root, "aaaaaaaa-0000-0000-0000-000000000000");
        let mut lib = Library::open(&mine);
        assert!(lib.adopt_legacy(&legacy));
        assert_eq!(lib.items().len(), 1);
        assert_eq!(lib.items()[0].id, id);
        let back = lib.read_png(&id).expect("搬过来的贴图读不回来");
        assert_eq!(back.len(), bytes.len(), "搬过来的贴图长度变了");
        assert_eq!(back, bytes, "搬过来的贴图内容变了");
        // 旧库还在原地（账号目录就挂在它下面），但已经盖了「收过了」的章。
        assert!(legacy.join("legacy-taken").is_file());

        let other = dir_for(&root, "bbbbbbbb-0000-0000-0000-000000000000");
        let mut other = Library::open(&other);
        assert!(!other.adopt_legacy(&legacy));
        assert!(other.is_empty());
    }

    #[test]
    fn a_shelf_that_already_has_something_keeps_it() {
        let root = temp_dir("keep");
        let legacy = root.join("skinlib");
        {
            let mut old = Library::open(&legacy);
            old.save(&skin(44), Variant::Classic, None).unwrap();
        }
        let mine = dir_for(&root, "cccccccc-0000-0000-0000-000000000000");
        let mut lib = Library::open(&mine);
        lib.save(&skin(55), Variant::Slim, Some("自己的")).unwrap();
        assert!(!lib.adopt_legacy(&legacy));
        assert_eq!(lib.items().len(), 1);
        assert_eq!(lib.items()[0].name, "自己的");
    }

    #[test]
    fn a_saved_skin_comes_back_after_reopening() {
        let dir = temp_dir("reopen");
        let bytes = skin(10);
        let id = {
            let mut lib = Library::open(&dir);
            lib.save(&bytes, Variant::Slim, Some("夜里那张")).unwrap()
        };
        let lib = Library::open(&dir);
        assert_eq!(lib.items().len(), 1);
        let item = lib.get(&id).unwrap();
        assert_eq!(item.name, "夜里那张");
        assert_eq!(item.variant, Variant::Slim);
        assert_eq!(lib.read_png(&id).unwrap(), bytes);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_same_picture_with_two_models_is_two_templates() {
        let dir = temp_dir("variant");
        let bytes = skin(20);
        let mut lib = Library::open(&dir);
        let classic = lib.save(&bytes, Variant::Classic, None).unwrap();
        let slim = lib.save(&bytes, Variant::Slim, None).unwrap();
        assert_ne!(classic, slim);
        assert_eq!(lib.items().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saving_the_same_picture_twice_updates_the_one_entry() {
        let dir = temp_dir("dedupe");
        let bytes = skin(30);
        let mut lib = Library::open(&dir);
        let first = lib.save(&bytes, Variant::Classic, Some("旧名字")).unwrap();
        let again = lib.save(&bytes, Variant::Classic, None).unwrap();
        assert_eq!(first, again);
        assert_eq!(lib.items().len(), 1);
        // 没给新名字就留着旧的。
        assert_eq!(lib.items()[0].name, "旧名字");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_picture_that_could_not_be_uploaded_is_refused_here() {
        let dir = temp_dir("bad");
        let mut lib = Library::open(&dir);
        // 32×32 不是官方认的尺寸，存进来也只会在上传时被拒。
        let small = encode_png(&vec![0u8; 32 * 32 * 4], 32, 32);
        assert!(lib.save(&small, Variant::Classic, None).is_err());
        assert!(lib.is_empty());
        assert!(!lib.png_path("whatever").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn removing_a_template_takes_its_picture_with_it() {
        let dir = temp_dir("remove");
        let bytes = skin(40);
        let mut lib = Library::open(&dir);
        let id = lib.save(&bytes, Variant::Classic, None).unwrap();
        assert!(lib.png_path(&id).is_file());
        lib.remove(&id).unwrap();
        assert!(lib.is_empty());
        assert!(!lib.png_path(&id).exists());
        // 重新打开也不会冒出来。
        assert!(Library::open(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_picture_deleted_by_hand_drops_out_of_the_index() {
        let dir = temp_dir("orphan");
        let bytes = skin(50);
        let mut lib = Library::open(&dir);
        let id = lib.save(&bytes, Variant::Classic, None).unwrap();
        std::fs::remove_file(lib.png_path(&id)).unwrap();
        let lib = Library::open(&dir);
        assert!(lib.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_broken_index_leaves_an_empty_library_that_still_works() {
        let dir = temp_dir("broken");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.json"), "{ 这不是 JSON").unwrap();
        let mut lib = Library::open(&dir);
        assert!(lib.is_empty());
        assert!(lib.error.is_some());
        // 坏索引挡不住存新的：存完错误清掉，索引也重写成合法的。
        lib.save(&skin(60), Variant::Classic, None).unwrap();
        assert!(lib.error.is_none());
        assert_eq!(Library::open(&dir).items().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_name_is_trimmed_to_one_line_and_capped() {
        assert_eq!(clean_name("  夜里那张  "), "夜里那张");
        assert_eq!(clean_name("上\n下"), "上 下");
        let long: String = "皮".repeat(NAME_MAX + 8);
        assert_eq!(clean_name(&long).chars().count(), NAME_MAX);
    }

    #[test]
    fn the_default_name_counts_upwards() {
        let dir = temp_dir("names");
        let mut lib = Library::open(&dir);
        lib.save(&skin(70), Variant::Classic, None).unwrap();
        lib.save(&skin(80), Variant::Classic, None).unwrap();
        let names: Vec<&str> = lib.items().iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["皮肤 1", "皮肤 2"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 库跟着账号数据走：根一换，整架贴图要跟着挪过去，不能留在老地方。
    #[test]
    fn a_shelf_follows_the_account_root() {
        let old = temp_dir("move-old");
        let new = temp_dir("move-new");
        let account = "dddddddd-0000-0000-0000-000000000000";
        let bytes = skin(90);
        let id = {
            let mut lib = Library::open(dir_for(&old, account));
            lib.save(&bytes, Variant::Slim, Some("跟着走")).unwrap()
        };

        assert!(migrate_account(&old, &new, account));
        assert!(!dir_for(&old, account).exists(), "老位置该腾干净");
        let lib = Library::open(dir_for(&new, account));
        assert_eq!(lib.items().len(), 1);
        assert_eq!(lib.items()[0].name, "跟着走");
        assert_eq!(lib.read_png(&id).unwrap(), bytes, "搬过去的内容变了");

        // 再搬一次什么都不做：新位置上那份已经是最新的，不能被老路径盖掉。
        assert!(!migrate_account(&old, &new, account));
        assert_eq!(Library::open(dir_for(&new, account)).items().len(), 1);

        let _ = std::fs::remove_dir_all(&old);
        let _ = std::fs::remove_dir_all(&new);
    }

    /// 新位置已经有库时不许覆盖：那是现在在用的那份。
    #[test]
    fn a_newer_shelf_is_not_overwritten_by_the_old_one() {
        let old = temp_dir("keep-old");
        let new = temp_dir("keep-new");
        let account = "eeeeeeee-0000-0000-0000-000000000000";
        {
            let mut lib = Library::open(dir_for(&old, account));
            lib.save(&skin(100), Variant::Classic, Some("老的")).unwrap();
        }
        {
            let mut lib = Library::open(dir_for(&new, account));
            lib.save(&skin(110), Variant::Classic, Some("新的")).unwrap();
        }
        assert!(!migrate_account(&old, &new, account));
        let lib = Library::open(dir_for(&new, account));
        assert_eq!(lib.items().len(), 1);
        assert_eq!(lib.items()[0].name, "新的");
        let _ = std::fs::remove_dir_all(&old);
        let _ = std::fs::remove_dir_all(&new);
    }

    /// 账号被删：整架贴图跟着走，目录里什么都不该剩下。
    #[test]
    fn removing_an_account_takes_its_whole_shelf() {
        let root = temp_dir("purge");
        let account = "ffffffff-0000-0000-0000-000000000000";
        let dir = dir_for(&root, account);
        {
            let mut lib = Library::open(&dir);
            lib.save(&skin(120), Variant::Classic, None).unwrap();
            lib.save(&skin(130), Variant::Slim, None).unwrap();
        }
        assert!(dir.is_dir());

        assert!(purge_account(&root, account).is_ok());
        assert!(!dir.exists(), "整架贴图该一起消失");
        // 删过了再删一次也算成功：调用方要的是「删完之后没有」，不是「删过一次」。
        assert!(purge_account(&root, account).is_ok());
        // 别人的库不该被顺带删掉。
        let other = dir_for(&root, "11111111-1111-1111-1111-111111111111");
        let mut lib = Library::open(&other);
        lib.save(&skin(140), Variant::Classic, None).unwrap();
        assert!(purge_account(&root, account).is_ok());
        assert!(other.is_dir());

        let _ = std::fs::remove_dir_all(&root);
    }
}
