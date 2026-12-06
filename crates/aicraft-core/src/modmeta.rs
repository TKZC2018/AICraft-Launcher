//! 从模组 jar 里读出它自己声明的身份：模组 id 与英文名。
//!
//! 管理页的模组列表第一行要写「中文名（英文名）」。中文名去 [`crate::modzh`]
//! 那张表里查，可那张表是按 **slug** 索引的 —— jar 里没有 slug，只有 `id`
//! 和 `name`。两边对得上的比想象中多（Fabric 的 `id` 常常就是 Modrinth 的
//! slug：`sodium`、`fabric-api`、`carpet`），对不上时再拿 `name` 去比表里的
//! 英文标题。两样都比不上，就当这张表没收录，界面显示英文名。
//!
//! 为什么不在列表里直接开 jar：那里每帧都要画。结论由调用方缓存，这里只负责
//! 「给我一个 jar，我给你它自己说的名字」。

use std::io;
use std::path::Path;

use crate::json;
use crate::natives;

/// 元数据文件不该有多大：超了就当没有，别为了一个名字把几十 MB 读进来。
const MAX_META_BYTES: u64 = 256 * 1024;

/// `id` 与 `name` 的长度上限。
///
/// 这两个字段是 jar 里作者随便写的字符串，整整 256 KiB 塞进来也不犯法。
/// 界面上要画它们，日志里要写它们，比对中文名时还要拿它们查表 ——
/// 都没有理由让一个字段吃掉几百 KB。
const MAX_ID_LEN: usize = 100;
const MAX_NAME_LEN: usize = 200;

/// 把 jar 里的一个字段收拾成能摆在界面上的样子。
///
/// 控制字符要换掉：换行能把列表里的一行劈成两行，也能把日志搅乱。
/// 按字符而不是字节截断，免得把一个多字节字符劈成半个。
fn clean_field(text: &str, max: usize) -> String {
    text.trim()
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(max)
        .collect::<String>()
        .trim()
        .to_string()
}

/// 一个模组自己声明的身份。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// 模组 id（Fabric 的 `id`、Forge 的 `modId`）。查中文名先拿它当 slug 试。
    pub id: String,
    /// 界面上写的那半截（`name` / `displayName`）。
    pub name: String,
}

impl Identity {
    /// jar 读不出来时退回文件名。
    ///
    /// 占位 jar、坏包、只读了一半的文件都会走到这里。去掉的只有我们自己加的
    /// `.disabled` 和 `.jar` 后缀 —— 剩下的 `sodium-fabric-0.5.0` 至少还看得出
    /// 是哪个模组，比一行空白强。
    pub fn from_filename(filename: &str) -> Identity {
        let name = crate::instance::mod_display_name(filename);
        let stem = name
            .strip_suffix(".jar")
            .or_else(|| name.strip_suffix(".JAR"))
            .unwrap_or(name);
        Identity {
            id: String::new(),
            name: stem.to_string(),
        }
    }
}

/// 一个模组自己声明的身份，连同它愿意公开的那几个地址。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Meta {
    pub identity: Identity,
    /// 源码仓库（目前只认 GitHub）。
    ///
    /// 作者没写 `contact.sources`、或者写的是别家的地址时为 `None`：界面上
    /// 那一颗键就该锁着，而不是把玩家送去一个 404。
    pub github: Option<String>,
}

/// 读一个 jar 的自我声明。读不出来（不是 zip、没有元数据）返回 `None`。
pub fn read(jar: &Path) -> io::Result<Option<Identity>> {
    Ok(read_meta(jar)?.map(|meta| meta.identity))
}

/// 同上，但连它声明的链接一起带回来。
///
/// 身份和链接出自同一份清单文件：分成两次读等于把同一个 jar 开两遍，
/// 而一次刷新就是几十个 jar。
pub fn read_meta(jar: &Path) -> io::Result<Option<Meta>> {
    // 只读中央目录再挑那一个条目：模组 jar 常有几十 MB，整份读进来只为
    // 一句 `"name": "Sodium"` 不划算。
    let entries = natives::read_zip_index(jar)?;
    if let Some(entry) = find(&entries, "fabric.mod.json")
        && let Some(text) = read_text(entry, jar)
        && let Some(meta) = fabric_meta(&text)
    {
        return Ok(Some(meta));
    }
    // NeoForge 的清单优先于 Forge 的：同一个 jar 两个都带时，NeoForge 那份
    // 才是它现在维护的。
    for name in ["META-INF/neoforge.mods.toml", "META-INF/mods.toml"] {
        if let Some(entry) = find(&entries, name)
            && let Some(text) = read_text(entry, jar)
            && let Some(meta) = toml_meta(&text)
        {
            return Ok(Some(meta));
        }
    }
    Ok(None)
}

/// `fabric.mod.json` 里的 `id` 与 `name`。
pub fn fabric_identity(text: &str) -> Option<Identity> {
    fabric_meta(text).map(|meta| meta.identity)
}

/// `fabric.mod.json` 里的 `id`、`name`，以及 `contact` 里那个 GitHub 地址。
pub fn fabric_meta(text: &str) -> Option<Meta> {
    let root = json::parse(text).ok()?;
    let id = clean_field(
        root.get("id").and_then(|v| v.as_str()).unwrap_or(""),
        MAX_ID_LEN,
    );
    let name = clean_field(
        root.get("name").and_then(|v| v.as_str()).unwrap_or(""),
        MAX_NAME_LEN,
    );
    if id.is_empty() && name.is_empty() {
        return None;
    }
    let identity = Identity {
        name: if name.is_empty() { id.clone() } else { name },
        id,
    };
    // `contact` 里有 `homepage` / `sources` / `issues` 三格，只有指向代码
    // 仓库的那条才配做成「GitHub」键。顺序是「源码 → 主页 → 问题追踪」：
    // 作者写了源码地址时，玩家想看的正是那个仓库。
    let mut github = None;
    if let Some(contact) = root.get("contact") {
        for key in ["sources", "homepage", "issues"] {
            if let Some(url) = contact.get(key).and_then(|v| v.as_str())
                && let Some(repo) = github_from(url)
            {
                github = Some(repo);
                break;
            }
        }
    }
    Some(Meta { identity, github })
}

/// `mods.toml` / `neoforge.mods.toml` 里第一个 `[[mods]]` 段的 `modId` 与
/// `displayName`。
///
/// 不引 TOML 解析器：整份文件里我们只要两个键，而它们都长成 `键 = "值"`。
/// 一个 jar 里塞好几个模组是极少数，列表里也只摆得下第一张脸。
pub fn toml_identity(text: &str) -> Option<Identity> {
    toml_meta(text).map(|meta| meta.identity)
}

/// 同上，外加 `displayURL` 里那个 GitHub 地址。
///
/// Forge 这边没有 `contact` 那样的结构，只有一条 `displayURL` —— 作者多半
/// 填的就是仓库主页。
pub fn toml_meta(text: &str) -> Option<Meta> {
    let mut id = String::new();
    let mut name = String::new();
    let mut url = String::new();
    let mut in_mods = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("[[") {
            // 已经是第二段了：后面那些属于另一个模组，不关这一行的事。
            if in_mods {
                break;
            }
            in_mods = line.starts_with("[[mods]]");
            continue;
        }
        if line.starts_with('[') {
            // `[mods.jei]` 这种子表还是属于同一个模组，别在这里收手；
            // 只有到了别的顶层段才该停。
            continue;
        }
        if !in_mods {
            continue;
        }
        if id.is_empty()
            && let Some(value) = toml_value(line, "modId")
        {
            id = value;
        }
        if name.is_empty()
            && let Some(value) = toml_value(line, "displayName")
        {
            name = value;
        }
        if url.is_empty()
            && let Some(value) = toml_value(line, "displayURL")
        {
            url = value;
        }
    }
    if id.is_empty() && name.is_empty() {
        return None;
    }
    let identity = Identity {
        name: if name.is_empty() { id.clone() } else { name },
        id,
    };
    Some(Meta {
        identity,
        github: github_from(&url),
    })
}

/// 从一个 URL 里认出 GitHub 仓库，拼成 `https://github.com/owner/repo`。
///
/// 只认 `github.com` 本身：`gist.github.com`、`raw.githubusercontent.com`
/// 这些都不该做成「GitHub」那颗键 —— 点开要么是单文件，要么是裸 HTML。
/// 末尾的 `.git`、多余路径段（`/tree/1.21`）一并切掉，仓库主页才是家。
fn github_from(url: &str) -> Option<String> {
    let rest = url.trim();
    let rest = rest
        .strip_prefix("https://")
        .or_else(|| rest.strip_prefix("http://"))
        .unwrap_or(rest);
    let rest = rest.strip_prefix("www.").unwrap_or(rest);
    // 只认 `github.com/`：从前这里还有一条 `strip_prefix("github.com")` 兜底，
    // 于是 `github.company.com/x/y`、`github.com.evil.com/a/b` 都算数 ——
    // 前缀匹配看不出后面还跟着东西。
    let rest = rest.strip_prefix("github.com/")?;
    // 查询串和锚点先截掉：`?tab=readme-ov-file` 是浏览器自己的事，
    // 把它算进仓库名只会让一个完全正常的地址被拒。
    let rest = match rest.find(['?', '#']) {
        Some(i) => &rest[..i],
        None => rest,
    };
    let mut parts = rest.split('/').filter(|part| !part.is_empty());
    let owner = parts.next()?;
    let repo = parts.next()?.trim_end_matches(".git");
    if !is_repo_segment(owner) || !is_repo_segment(repo) {
        return None;
    }
    Some(format!("https://github.com/{}/{}", owner, repo))
}

/// 这个字符串像不像一个 mod 的 slug / id。
///
/// 判断只认 ASCII 字母、数字、`-` 与 `_` —— Fabric 的 `id`、Forge 的 `modId`
/// 实际都是这个形状（`sodium`、`fabric-api`、`create_1`）。拼进网址之前先过一遍：
/// 这些值来自本地 jar，作者想写什么都行，而拼出来的地址最后要交给 `explorer.exe`。
pub fn looks_like_slug(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 100
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

/// GitHub 的账号名与仓库名只由这些字符组成。
///
/// 这一层不是多余的：`contact.sources` 是 jar 里作者随便写的字段，本地装的任何
/// 一个 jar（包括整合包里带的）都能改。上面的前缀判断只保证「地址以
/// `github.com/` 开头」，可 owner 段里塞一个空格，拼出来的就是
/// `https://github.com/a b/c` —— 交到 `explorer.exe` 手里时，它按自己的规矩
/// 解析命令行，未必还当我们是同一个地址。所以拼之前先确认这两段「像个名字」。
fn is_repo_segment(text: &str) -> bool {
    // 全是点的段（`.`、`..`）在白名单里合法，可它在路径里有别的意思：
    // `https://github.com/owner/..` 交到浏览器手里会被规整到别处去。
    !text.is_empty()
        && text.len() <= 100
        && !text.chars().all(|c| c == '.')
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// 拆一行 `键 = "值"`。注释和没加引号的值都按最简单的规矩处理。
fn toml_value(line: &str, key: &str) -> Option<String> {
    let rest = line.strip_prefix(key)?;
    // `modId` 是 `modIdX` 的前缀：后面必须紧跟空白或等号才算同一个键。
    if !rest.starts_with(|c: char| c.is_whitespace() || c == '=') {
        return None;
    }
    let rest = rest.trim_start().strip_prefix('=')?;
    let value = rest.trim();
    let value = if let Some(v) = value.strip_prefix('"') {
        v.split('"').next()?
    } else if let Some(v) = value.strip_prefix('\'') {
        v.split('\'').next()?
    } else {
        value.split('#').next()?.trim()
    };
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

/// 按条目名查一条（ZIP 里重名不常见，取第一条就够）。
fn find<'a>(entries: &'a [natives::ZipEntry], name: &str) -> Option<&'a natives::ZipEntry> {
    entries
        .iter()
        .find(|e| !e.is_dir && e.name.trim_start_matches('/') == name)
}

/// 读一个元数据条目，太大的当没有。
fn read_text(entry: &natives::ZipEntry, jar: &Path) -> Option<String> {
    if entry.uncompressed_size > MAX_META_BYTES {
        return None;
    }
    let bytes = entry.read_data_within(jar, MAX_META_BYTES).ok()?;
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fabric_manifest_gives_its_id_and_name() {
        let identity = fabric_identity(
            r#"{"schemaVersion":1,"id":"sodium","name":"Sodium","version":"0.5.0"}"#,
        )
        .unwrap();
        assert_eq!(identity.id, "sodium");
        assert_eq!(identity.name, "Sodium");
    }

    #[test]
    fn a_fabric_manifest_without_a_name_falls_back_to_the_id() {
        let identity = fabric_identity(r#"{"id":"lithium"}"#).unwrap();
        assert_eq!(identity.name, "lithium");
    }

    #[test]
    fn a_broken_or_empty_manifest_is_not_an_identity() {
        assert!(fabric_identity("not json").is_none());
        assert!(fabric_identity(r#"{"schemaVersion":1}"#).is_none());
    }

    #[test]
    fn a_forge_manifest_gives_its_mod_id_and_display_name() {
        let text = r#"
            modLoader="javafml"
            loaderVersion="[47,)"
            [[mods]]
            modId="jei"
            displayName="Just Enough Items"
            logoFile="logo.png"
        "#;
        let identity = toml_identity(text).unwrap();
        assert_eq!(identity.id, "jei");
        assert_eq!(identity.name, "Just Enough Items");
    }

    #[test]
    fn only_the_first_mod_section_counts() {
        // 第二个 `[[mods]]` 是另一个模组；列表里一行只写一个名字。
        let text = r#"
            [[mods]]
            modId="first"
            displayName="First Mod"
            [[mods]]
            modId="second"
            displayName="Second Mod"
        "#;
        let identity = toml_identity(text).unwrap();
        assert_eq!(identity.id, "first");
    }

    #[test]
    fn a_key_that_only_starts_the_same_is_not_the_same_key() {
        // `modIdX` 不是 `modId`：认错了会把别的字段当成 id。
        assert!(toml_value("modIdX=\"nope\"", "modId").is_none());
        assert_eq!(
            toml_value("modId = \"jei\"", "modId").as_deref(),
            Some("jei")
        );
        assert_eq!(
            toml_value("displayName='A Mod'", "displayName").as_deref(),
            Some("A Mod")
        );
    }

    #[test]
    fn a_manifest_we_cannot_read_falls_back_to_the_filename() {
        let identity = Identity::from_filename("sodium-fabric-0.5.0.jar.disabled");
        assert_eq!(identity.name, "sodium-fabric-0.5.0");
        assert!(identity.id.is_empty());
        assert_eq!(Identity::from_filename("lithium.jar").name, "lithium");
    }

    #[test]
    fn a_real_jar_is_read_from_its_central_directory() {
        let tmp = crate::testutil::fresh_dir("modmeta-jar");
        let jar = tmp.join("sodium.jar");
        let manifest = r#"{"schemaVersion":1,"id":"sodium","name":"Sodium"}"#;
        std::fs::write(&jar, make_zip(&[("fabric.mod.json", manifest.as_bytes())])).unwrap();

        let identity = read(&jar).unwrap().unwrap();
        assert_eq!(identity.id, "sodium");
        assert_eq!(identity.name, "Sodium");

        // 空文件（占位 jar）不是 zip：不该 panic，也不该编一个名字出来。
        let empty = tmp.join("empty.jar");
        std::fs::write(&empty, b"").unwrap();
        assert!(read(&empty).is_err());
    }

    #[test]
    fn a_fabric_contact_block_gives_its_github_repo() {
        let meta = fabric_meta(
            r#"{"id":"sodium","name":"Sodium","contact":{"homepage":"https://modrinth.com/mod/sodium","sources":"https://github.com/CaffeineMC/sodium-fabric"}}"#,
        )
        .unwrap();
        // 主页是 Modrinth、源码是 GitHub：那颗键要的正是源码。
        assert_eq!(
            meta.github.as_deref(),
            Some("https://github.com/CaffeineMC/sodium-fabric")
        );
    }

    #[test]
    fn a_contact_block_without_github_leaves_the_repo_empty() {
        let meta =
            fabric_meta(r#"{"id":"x","name":"X","contact":{"homepage":"https://example.com/x"}}"#)
                .unwrap();
        assert_eq!(meta.github, None);
    }

    #[test]
    fn a_github_url_is_cut_down_to_the_repository() {
        // 作者常把 `.git`、版本树、README 的路径一起贴进来。
        assert_eq!(
            github_from("https://github.com/CaffeineMC/sodium-fabric.git").as_deref(),
            Some("https://github.com/CaffeineMC/sodium-fabric")
        );
        assert_eq!(
            github_from("https://github.com/owner/repo/tree/1.21").as_deref(),
            Some("https://github.com/owner/repo")
        );
        // 不是 GitHub 的地址一律不认：那颗键宁可锁着，也不把人送去 404。
        assert_eq!(github_from("https://gitlab.com/owner/repo"), None);
        assert_eq!(github_from("https://gist.github.com/owner/abc"), None);
        assert_eq!(github_from(""), None);
    }

    /// `contact.sources` 是 jar 里作者随便写的字段。拼出来的地址要交给
    /// `explorer.exe`，所以 owner / repo 两段必须先「像个名字」。
    #[test]
    fn a_repo_name_with_odd_characters_is_not_a_link() {
        for bad in [
            "https://github.com/a b/c",
            "https://github.com/owner/re po",
            "https://github.com/owner/re\"po",
            "https://github.com/owner/re\tpo",
            "https://github.com/owner/r%20epo",
            "https://github.com/owner/re|po",
        ] {
            assert_eq!(github_from(bad), None, "这个不该拼成链接：{}", bad);
        }
        // 正常的仓库名里带点、横线、下划线都算数。
        assert_eq!(
            github_from("https://github.com/owner/my.mod-1_2").as_deref(),
            Some("https://github.com/owner/my.mod-1_2")
        );
    }

    /// 主机名是前缀匹配、还是整段相等，差得很远。
    #[test]
    fn only_the_real_github_host_counts() {
        for bad in [
            "https://github.company.com/x/y",
            "https://github.com.evil.com/a/b",
            "https://notgithub.com/a/b",
        ] {
            assert_eq!(github_from(bad), None, "这不是 github.com：{}", bad);
        }
    }

    /// 全是点的路径段会被浏览器规整到别的地方去，不能当仓库名用。
    #[test]
    fn a_dots_only_segment_is_not_a_repo() {
        assert_eq!(github_from("https://github.com/owner/.."), None);
        assert_eq!(github_from("https://github.com/../repo"), None);
        assert_eq!(github_from("https://github.com/owner/."), None);
    }

    /// 带查询串、锚点的是正常地址，该留下前面的仓库。
    #[test]
    fn a_query_or_anchor_does_not_disqualify_a_repo() {
        assert_eq!(
            github_from("https://github.com/owner/repo?tab=readme-ov-file").as_deref(),
            Some("https://github.com/owner/repo")
        );
        assert_eq!(
            github_from("https://github.com/owner/repo#readme").as_deref(),
            Some("https://github.com/owner/repo")
        );
    }

    /// jar 里的 id / name 没有长度限制，也不保证可打印。
    #[test]
    fn oversized_fields_are_cut_the_same_way_every_time() {
        let long_id = "a".repeat(500);
        let long_name = "b".repeat(800);
        let json_text = format!(r#"{{"id":"{}","name":"{}"}}"#, long_id, long_name);
        let meta = fabric_meta(&json_text).unwrap();
        assert_eq!(meta.identity.id.chars().count(), MAX_ID_LEN);
        assert_eq!(meta.identity.name.chars().count(), MAX_NAME_LEN);
    }

    #[test]
    fn control_characters_never_reach_the_ui() {
        let meta = fabric_meta(r#"{"id":"so\ndium","name":"So\tduim"}"#).unwrap();
        assert!(!meta.identity.id.contains('\n'), "id 里不该留换行");
        assert!(!meta.identity.name.contains('\t'), "name 里不该留制表符");
        // 收拾过之后还得看得出是谁
        assert!(meta.identity.id.starts_with("so"));
    }

    #[test]
    fn a_slug_is_only_letters_digits_and_dashes() {
        assert!(looks_like_slug("sodium"));
        assert!(looks_like_slug("fabric-api"));
        assert!(looks_like_slug("create_1"));
        assert!(!looks_like_slug(""));
        assert!(!looks_like_slug("a b"));
        assert!(!looks_like_slug("a/b"));
        assert!(!looks_like_slug("a\\b"));
        assert!(!looks_like_slug("a?x=1"));
        assert!(!looks_like_slug("a%20b"));
    }

    #[test]
    fn a_forge_manifest_reads_its_display_url() {
        let meta = toml_meta(
            r#"
[[mods]]
modId="carpet"
displayName="Carpet Mod"
displayURL="https://github.com/gnembon/fabric-carpet"
"#,
        )
        .unwrap();
        assert_eq!(meta.identity.id, "carpet");
        assert_eq!(meta.identity.name, "Carpet Mod");
        assert_eq!(
            meta.github.as_deref(),
            Some("https://github.com/gnembon/fabric-carpet")
        );
    }

    /// 拼一个只装 stored 记录的最小 ZIP —— 本体在 `testutil` 里，两边共用。
    fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        crate::testutil::make_zip(entries)
    }
}
