//! 认出一个盘上的 jar 在 Modrinth 上是哪个项目。
//!
//! jar 自己声明的 id（`fabric.mod.json` 的 `id`、Forge 的 `modId`）常常
//! **不是** Modrinth 的短名：`antideath-survival-assistant` 那份 jar 里写的是
//! `asa`。拿 id 硬拼地址会拼出一个软 404 —— `https://modrinth.com/mod/asa`
//! 回的是 HTTP 200，标题却是「Project not found」，玩家点进去只看到一句
//! 「找不到」。
//!
//! 唯一靠得住的问法是按**文件指纹**：Modrinth 的 `/v2/version_files` 收一组
//! SHA-1，回来每个文件属于哪个项目。问到的结果按「路径 + 大小 + 修改时间」
//! 记在数据目录里，之后开会话直接查表，不再为同一批 jar 重复联网。
//!
//! 认不出来的（自己编译的、改过的、别处下的）一律不给答案 —— 让界面把那颗
//! 键锁着，比把人送去一个不相干的模组页要好。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::json::{self, Json};
use crate::loader::MODRINTH_API;

/// 一次反查最多塞多少个 SHA-1。Modrinth 的上限是 100。
const BATCH: usize = 100;

/// 缓存文件在数据目录下的名字。
const CACHE_FILE: &str = "modrinth-projects.json";

/// 停用标记。算缓存键时先去掉它：改名不等于换了内容。
const DISABLED_SUFFIX: &str = ".disabled";

/// 一个 jar 在 Modrinth 上的身份。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    /// 项目 id（`Q9lVw8oc`）。作者改短名时它不变。
    pub id: String,
    /// 短名（`antideath-survival-assistant`），地址里用它更好看。
    pub slug: String,
    /// 项目名（`AntiDeath-Survival-Assistant`），界面上显示用。
    pub title: String,
}

impl Project {
    /// 项目页地址。
    ///
    /// 用短名而不是 id：`/mod/Q9lVw8oc` 也能开，但地址栏里那串东西
    /// 玩家读不出是什么，转发给朋友也看不出是哪一页。
    pub fn page(&self) -> String {
        let slug = if self.slug.is_empty() {
            &self.id
        } else {
            &self.slug
        };
        format!("https://modrinth.com/mod/{}", slug)
    }
}

/// 一个等着认的 jar。
#[derive(Debug, Clone)]
pub struct Ask {
    pub path: PathBuf,
    pub bytes: u64,
    /// 修改时间（UTC 秒）。读不到就是 `None`。
    pub modified: Option<u64>,
}

/// 缓存里的一条。
#[derive(Debug, Clone)]
struct Entry {
    bytes: u64,
    modified: Option<u64>,
    /// 算出来的指纹，留着给「同一份文件换了名字」用。
    sha1: String,
    project: Project,
}

/// 盘上那份 `modrinth-projects.json` 的内存样子。
///
/// 两个索引：`by_path` 是落盘的那些条（键是规整过的路径），`by_hash` 不落盘，
/// 只用来在算完指纹之后先看一眼「这一份是不是已经认过了」—— 同一个 jar
/// 换个文件名、或者把 `.disabled` 去掉，都不必再问一次网络。
#[derive(Default)]
pub struct Cache {
    by_path: HashMap<String, Entry>,
    by_hash: HashMap<String, Project>,
    /// 这一次有没有改过 —— 没改就不必写盘。
    dirty: bool,
}

/// 缓存键：路径小写、去掉 `.disabled` 尾。
///
/// 小写是因为 Windows 的文件名不区分大小写：同一个文件用 `Mods` 和 `mods`
/// 两种写法指过来，该落在同一条上。
fn cache_key(path: &Path) -> String {
    let text = path.to_string_lossy().to_ascii_lowercase();
    match text.strip_suffix(DISABLED_SUFFIX) {
        Some(bare) => bare.to_string(),
        None => text,
    }
}

impl Cache {
    /// 缓存文件该放哪儿。
    pub fn path() -> PathBuf {
        crate::settings::data_dir().join(CACHE_FILE)
    }

    /// 读盘。文件不在、读不动、内容坏了都当成空缓存。
    ///
    /// 坏文件不报警：它只是「上次认出来的那些」，丢了顶多重问一次网络。
    pub fn load(path: &Path) -> Cache {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Cache::default();
        };
        Cache::from_json(&text)
    }

    /// 从 JSON 文本还原。解析不了就是空缓存。
    fn from_json(text: &str) -> Cache {
        let mut cache = Cache::default();
        let Ok(root) = json::parse(text) else {
            return cache;
        };
        let Some(items) = root.as_array() else {
            return cache;
        };
        for item in items {
            let Some(path) = item.get("path").and_then(Json::as_str) else {
                continue;
            };
            let Some(id) = item.get("id").and_then(Json::as_str) else {
                continue;
            };
            let Some(slug) = item.get("slug").and_then(Json::as_str) else {
                continue;
            };
            // 大小与指纹缺一不可：没有它们就没法判断这份缓存还算不算数。
            let Some(bytes) = item.get("bytes").and_then(Json::as_i64) else {
                continue;
            };
            let Some(sha1) = item.get("sha1").and_then(Json::as_str) else {
                continue;
            };
            if path.trim().is_empty() || id.is_empty() {
                continue;
            }
            let project = Project {
                id: id.to_string(),
                slug: slug.to_string(),
                title: item
                    .get("title")
                    .and_then(Json::as_str)
                    .unwrap_or(slug)
                    .to_string(),
            };
            cache.by_hash.insert(sha1.to_string(), project.clone());
            cache.by_path.insert(
                path.to_string(),
                Entry {
                    bytes: bytes.max(0) as u64,
                    modified: item
                        .get("modified")
                        .and_then(Json::as_i64)
                        .and_then(|value| u64::try_from(value).ok()),
                    sha1: sha1.to_string(),
                    project,
                },
            );
        }
        cache
    }

    /// 写回盘。没改过就什么都不做。
    ///
    /// 先写临时名再改名：写到一半断电不会留下一份半截的表，
    /// 那玩意儿比没有更糟 —— 下次启动会把它当真的读。
    pub fn save(&mut self, path: &Path) -> Result<(), String> {
        if !self.dirty {
            return Ok(());
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("无法创建缓存目录：{}", e))?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, self.to_json()).map_err(|e| format!("无法写入缓存：{}", e))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("无法保存缓存：{}", e))?;
        self.dirty = false;
        Ok(())
    }

    fn to_json(&self) -> String {
        let mut items: Vec<(&String, &Entry)> = self.by_path.iter().collect();
        // 排一下序：写成文件之后人能读，diff 也稳定
        items.sort_by(|a, b| a.0.cmp(b.0));
        let list: Vec<Json> = items
            .into_iter()
            .map(|(path, entry)| {
                let mut fields: Vec<(String, Json)> = vec![
                    ("path".to_string(), Json::Str(path.clone())),
                    ("bytes".to_string(), Json::Number(entry.bytes as f64)),
                    ("sha1".to_string(), Json::Str(entry.sha1.clone())),
                    ("id".to_string(), Json::Str(entry.project.id.clone())),
                    ("slug".to_string(), Json::Str(entry.project.slug.clone())),
                    ("title".to_string(), Json::Str(entry.project.title.clone())),
                ];
                if let Some(modified) = entry.modified {
                    fields.push(("modified".to_string(), Json::Number(modified as f64)));
                }
                Json::Object(fields)
            })
            .collect();
        json::write(&Json::Array(list))
    }

    /// 这个 jar 认得吗（路径、大小、修改时间全对上才算）。
    pub fn get(&self, ask: &Ask) -> Option<&Project> {
        let entry = self.by_path.get(&cache_key(&ask.path))?;
        if entry.bytes == ask.bytes && entry.modified == ask.modified {
            return Some(&entry.project);
        }
        None
    }

    /// 记下一条。
    fn put(&mut self, ask: &Ask, sha1: &str, project: &Project) {
        self.by_hash.insert(sha1.to_string(), project.clone());
        let entry = Entry {
            bytes: ask.bytes,
            modified: ask.modified,
            sha1: sha1.to_string(),
            project: project.clone(),
        };
        let key = cache_key(&ask.path);
        let changed = match self.by_path.get(&key) {
            Some(old) => {
                old.bytes != entry.bytes
                    || old.modified != entry.modified
                    || old.sha1 != entry.sha1
                    || old.project != entry.project
            }
            None => true,
        };
        if changed {
            self.by_path.insert(key, entry);
            self.dirty = true;
        }
    }

    /// 收了多少条（测试与日志用）。
    pub fn len(&self) -> usize {
        self.by_path.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_path.is_empty()
    }
}

/// 反查这批 jar 各自属于哪个 Modrinth 项目。
///
/// 返回**认得出来的那些**；认不出的不在结果里 —— 调用方该把它们当成
/// 「Modrinth 上没有」，而不是「还没查」。
///
/// 网络请求分两趟：一趟问「这些指纹属于哪个项目」，一趟问「这些项目叫什么」。
/// 每趟按 100 个一批，两趟加起来是 2×⌈n/100⌉ 个请求 —— 一千个模组也就 20 个。
/// 算指纹是纯磁盘活，一千个 jar 大约六秒，所以这一步**必须**在后台线程跑。
pub fn resolve<F>(asks: &[Ask], cache: &mut Cache, mut on_progress: F) -> Vec<(PathBuf, Project)>
where
    F: FnMut(usize, usize, &str),
{
    let mut found: Vec<(PathBuf, Project)> = Vec::new();
    let mut pending: Vec<&Ask> = Vec::new();
    for ask in asks {
        match cache.get(ask) {
            Some(project) => found.push((ask.path.clone(), project.clone())),
            None => pending.push(ask),
        }
    }
    if pending.is_empty() {
        on_progress(asks.len(), asks.len(), "均已在缓存中");
        return found;
    }

    // 一、算指纹（纯磁盘活，不联网）
    on_progress(0, pending.len(), "正在计算文件指纹");
    let mut hashes: Vec<String> = Vec::with_capacity(pending.len());
    let mut owner: Vec<usize> = Vec::with_capacity(pending.len());
    for (index, ask) in pending.iter().enumerate() {
        let Ok(sha1) = crate::sha1::sha1_file_hex(&ask.path) else {
            continue;
        };
        hashes.push(sha1);
        owner.push(index);
    }

    // 二、指纹认过的先收下：同一个文件换了名字不必再问一遍
    let mut unknown: Vec<usize> = Vec::new();
    let mut hash_at: HashMap<usize, String> = HashMap::new();
    for (slot, sha1) in hashes.iter().enumerate() {
        let index = owner[slot];
        hash_at.insert(index, sha1.clone());
        // 先 clone 出来：要在同一个循环里回头改 cache，借着的引用得先松手
        match cache.by_hash.get(sha1).cloned() {
            Some(project) => {
                cache.put(pending[index], sha1, &project);
                found.push((pending[index].path.clone(), project));
            }
            None => unknown.push(index),
        }
    }
    if unknown.is_empty() {
        on_progress(pending.len(), pending.len(), "指纹均已匹配");
        return found;
    }

    // 三、批量反查：指纹 → 项目 id
    on_progress(0, unknown.len(), "正在向 Modrinth 反查模组来源");
    let mut project_of: HashMap<usize, String> = HashMap::new();
    for chunk in unknown.chunks(BATCH) {
        let list: Vec<String> = chunk
            .iter()
            .map(|index| format!("\"{}\"", hash_at[index]))
            .collect();
        let body = format!("{{\"hashes\":[{}],\"algorithm\":\"sha1\"}}", list.join(","));
        // 一批失败就跳过这一批：宁可这一批认不出，也不要把已查到的作废
        let Ok(response) = crate::transport::post_json(&lookup_url(), &body) else {
            continue;
        };
        if !response.is_success() {
            continue;
        }
        let Ok(root) = json::parse(&response.body) else {
            continue;
        };
        let Some(map) = root.as_object() else {
            continue;
        };
        for (hash, value) in map {
            let Some(project_id) = value.get("project_id").and_then(Json::as_str) else {
                continue;
            };
            let Some(index) = chunk
                .iter()
                .find(|index| hash_at[*index].as_str() == hash.as_str())
                .copied()
            else {
                continue;
            };
            project_of.insert(index, project_id.to_string());
        }
    }
    if project_of.is_empty() {
        on_progress(pending.len(), pending.len(), "这些模组均未收录于 Modrinth");
        return found;
    }

    // 四、补名字：项目 id → (slug, title)
    let mut unique: Vec<String> = project_of.values().cloned().collect();
    unique.sort();
    unique.dedup();
    on_progress(0, unique.len(), "正在查询项目名称");
    let info = project_info(&unique);
    for (index, project_id) in &project_of {
        let Some(project) = info.get(project_id) else {
            continue;
        };
        match hash_at.get(index) {
            Some(sha1) => {
                cache.put(pending[*index], sha1, project);
                found.push((pending[*index].path.clone(), project.clone()));
            }
            None => continue,
        }
    }
    on_progress(pending.len(), pending.len(), "识别完成");
    found
}

/// 按指纹反查的地址。
///
/// 模组更新检查（`modupdate`）问的是同一个接口，也靠它拿「指纹 → 项目」，
/// 两处各写一遍地址迟早会走形，所以放在这里给两边共用。
pub(crate) fn lookup_url() -> String {
    format!("{}/version_files", MODRINTH_API)
}

/// 批量问「这些项目 id 叫什么」。
pub(crate) fn projects_url(ids: &[String]) -> String {
    let list: Vec<String> = ids.iter().map(|id| format!("\"{}\"", id)).collect();
    format!(
        "{}/projects?ids={}",
        MODRINTH_API,
        crate::codec::urlencode(&format!("[{}]", list.join(",")))
    )
}

/// 项目 id → 项目。
///
/// 名字和短名在同一个响应里，顺手一起取，不用为了短名多跑一趟。
pub(crate) fn project_info(ids: &[String]) -> HashMap<String, Project> {
    let mut out = HashMap::new();
    for chunk in ids.chunks(BATCH) {
        let Ok(text) = crate::transport::fetch_text(&projects_url(chunk)) else {
            continue;
        };
        let Ok(root) = json::parse(&text) else {
            continue;
        };
        let Some(list) = root.as_array() else {
            continue;
        };
        for item in list {
            let Some(id) = item.get("id").and_then(Json::as_str) else {
                continue;
            };
            // 短名缺了就退回 id：两者都能打开项目页，只是 id 不好看。
            let slug = item
                .get("slug")
                .and_then(Json::as_str)
                .unwrap_or(id)
                .to_string();
            let title = item
                .get("title")
                .and_then(Json::as_str)
                .unwrap_or(&slug)
                .to_string();
            out.insert(
                id.to_string(),
                Project {
                    id: id.to_string(),
                    slug,
                    title,
                },
            );
        }
    }
    out
}
#[cfg(test)]
mod tests {
    use super::*;

    fn project(id: &str, slug: &str) -> Project {
        Project {
            id: id.to_string(),
            slug: slug.to_string(),
            title: format!("{} 的名字", slug),
        }
    }

    fn ask(path: &str, bytes: u64, modified: Option<u64>) -> Ask {
        Ask {
            path: PathBuf::from(path),
            bytes,
            modified,
        }
    }

    #[test]
    fn a_project_page_is_the_slug() {
        // asa 那份 jar 声明的 id 拼出来是软 404，只有短名能打开真页面
        let p = project("Q9lVw8oc", "antideath-survival-assistant");
        assert_eq!(
            p.page(),
            "https://modrinth.com/mod/antideath-survival-assistant"
        );
    }

    #[test]
    fn a_project_without_a_slug_still_has_a_page() {
        let p = project("Q9lVw8oc", "");
        assert_eq!(p.page(), "https://modrinth.com/mod/Q9lVw8oc");
    }

    #[test]
    fn the_projects_url_encodes_the_id_list() {
        let url = projects_url(&["abc".to_string(), "def".to_string()]);
        // 方括号和引号都必须编码：curl 会拿它们当 shell 元字符
        assert!(url.contains("ids=%5B"), "{}", url);
        assert!(url.contains("abc"), "{}", url);
        assert!(!url.contains('"'), "{}", url);
    }

    #[test]
    fn the_lookup_url_is_the_version_files_endpoint() {
        assert_eq!(lookup_url(), "https://api.modrinth.com/v2/version_files");
    }

    #[test]
    fn an_answer_survives_a_restart() {
        let dir = crate::testutil::fresh_dir("modslug-restart");
        let path = dir.join("cache.json");
        let one = ask("C:/mods/a.jar", 100, Some(5));
        let p = project("Q9lVw8oc", "antideath-survival-assistant");
        let mut cache = Cache::default();
        cache.put(&one, "abcdef", &p);
        cache.save(&path).expect("应能写盘");

        let reopened = Cache::load(&path);
        assert_eq!(reopened.get(&one), Some(&p));
        assert_eq!(reopened.len(), 1);
    }

    #[test]
    fn a_file_without_a_timestamp_still_round_trips() {
        let dir = crate::testutil::fresh_dir("modslug-notime");
        let path = dir.join("cache.json");
        let one = ask("C:/mods/a.jar", 100, None);
        let p = project("Q9lVw8oc", "real");
        let mut cache = Cache::default();
        cache.put(&one, "abcdef", &p);
        cache.save(&path).expect("应能写盘");

        assert_eq!(Cache::load(&path).get(&one), Some(&p));
    }

    #[test]
    fn a_changed_file_has_to_be_asked_again() {
        let mut cache = Cache::default();
        let one = ask("C:/mods/a.jar", 100, Some(5));
        cache.put(&one, "abcdef", &project("P", "real"));

        // 大小变了：作者重新打包过
        assert!(cache.get(&ask("C:/mods/a.jar", 200, Some(5))).is_none());
        // 修改时间变了：同一大小的另一份文件
        assert!(cache.get(&ask("C:/mods/a.jar", 100, Some(6))).is_none());
        // 原样问才算认得
        assert!(cache.get(&one).is_some());
    }

    #[test]
    fn the_same_jar_under_another_spelling_is_the_same_entry() {
        let mut cache = Cache::default();
        cache.put(
            &ask("C:/Mods/A.jar", 100, Some(5)),
            "abcdef",
            &project("P", "real"),
        );
        // Windows 的文件名不区分大小写，两种写法指同一个文件
        assert!(cache.get(&ask("c:/mods/a.jar", 100, Some(5))).is_some());
        // 停用只是改了个名，内容没变，不必重问
        assert!(
            cache
                .get(&ask("C:/Mods/A.jar.disabled", 100, Some(5)))
                .is_some()
        );
    }

    #[test]
    fn an_untouched_cache_is_never_written() {
        let dir = crate::testutil::fresh_dir("modslug-untouched");
        let path = dir.join("cache.json");
        let mut cache = Cache::default();
        cache.save(&path).expect("没改过就该是 Ok");
        assert!(!path.exists(), "没改过不该留下文件");
    }

    #[test]
    fn a_broken_cache_file_is_just_an_empty_one() {
        let dir = crate::testutil::fresh_dir("modslug-broken");
        let path = dir.join("cache.json");
        std::fs::write(&path, b"{not json").expect("应能写入");
        assert!(Cache::load(&path).is_empty());

        // 不是数组、条目缺字段，都当成没记过 —— 宁可重问，也别拿半条记录去拼地址
        let odd = Cache::from_json(
            "[{\"path\":\"a.jar\"},{\"path\":\"\",\"id\":\"P\",\"slug\":\"s\",\"bytes\":1,\"sha1\":\"h\"}]",
        );
        assert!(odd.is_empty());
        assert!(Cache::from_json("42").is_empty());
        assert!(Cache::from_json("[]").is_empty());
    }

    #[test]
    fn a_cache_that_already_knows_everything_asks_nobody() {
        let mut cache = Cache::default();
        let one = ask("C:/mods/a.jar", 100, Some(5));
        let two = ask("C:/mods/b.jar", 200, None);
        cache.put(&one, "aaaa", &project("P1", "one"));
        cache.put(&two, "bbbb", &project("P2", "two"));

        let mut last = String::new();
        let found = resolve(&[one.clone(), two.clone()], &mut cache, |_, _, what| {
            last = what.to_string();
        });
        assert_eq!(found.len(), 2);
        assert_eq!(last, "均已在缓存中");
        // 顺序跟输入一致，界面按列表位置配对
        assert_eq!(found[0].0, one.path);
        assert_eq!(found[1].0, two.path);
    }

    #[test]
    fn nothing_to_ask_means_no_work() {
        let mut cache = Cache::default();
        let mut called = false;
        let found = resolve(&[], &mut cache, |_, _, _| called = true);
        assert!(found.is_empty());
        assert!(called, "哪怕没事做也该报一次进度，界面才收得回状态");
    }
}
