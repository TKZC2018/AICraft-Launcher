//! 模组的中文名与 MC 模组百科条目。
//!
//! 数据来源：mcmod.cn 的模组列表（每页 32 个）与 Modrinth 下载量前 10000 的
//! 模组取交集。两边对不上的一律不收 —— 换错了比搜不到更糟。
//!
//! 表里的**中文名可以是空的**：百科上有一批条目（Fabric API、Collective 这类）
//! 标题本来就是英文，它们没有译名，但有条目号。这种行照样收，只是
//! [`chinese_name`] 返回 `None`、[`mcmod_id`] 仍然能拿到页面 ——
//! 「有没有中文名」和「百科上有没有收录」是两件事，别把它们写成同一个判断。
//!
//! 表本身是 `assets/modzh.bin`（压缩过的文本），由脚本生成：
//! `python E:/Minecraft/AICarft-Dev/scratch/gen_table.py`。这个文件是手写的，
//! 别让脚本覆盖它。
//!
//! 为什么不用 `&[(&str, &str, &str, &str)]` 直接写进源码：64 位上一个 `&str`
//! 是 16 字节（指针 + 长度），四段就是 64 字节的记账开销，比字串本身还多。
//! 两千多行的表用裸数组要 278 KB，压成 deflate 之后只有 66 KB。

use std::sync::OnceLock;

/// 压缩过的对照表：前 4 字节是解压后长度（小端 u32），后面是 raw deflate 流。
static PACKED: &[u8] = include_bytes!("../assets/modzh.bin");

type Row = (&'static str, &'static str, &'static str, &'static str);

/// 解出来的表，一行四段：slug、英文名、中文名、百科条目号。
///
/// 只在第一次查表时解一次，之后常驻。解压要几毫秒，摊在启动之后第一次搜索上
/// 完全看不出来；换来的是 exe 里少两百多 KB。
static TABLE: OnceLock<Vec<Row>> = OnceLock::new();

/// 手写补的条目：百科上有、但自动爬取没带回交集里的那十几个。
///
/// 键（第一段）按查表方向分两类，两类都得写：
///
/// - **Modrinth 的 slug** —— [`chinese_name`]、[`mcmod_page`]、[`translate`] 走这条，
///   界面拿到的是项目的 slug。
/// - **jar 自己声明的 mod id** —— [`name_of`]、[`page_of`] 先拿 id 当 slug 试一次；
///   两边不一样的项目（`entity_texture_features` 对 `entitytexturefeatures`）
///   必须各写一行，否则详情页认不出盘上那个 jar。
///
/// 中文名那一段只在「百科标题本来就是英文」时留空（`owo-lib`、`MaLiLib` 这批）：
/// 空着的意思是**有页面、没译名**，不是没收录。
// 一行一个模组，横着比对着看方便；拆成多行之后这张表就没法读了。
#[rustfmt::skip]
const MANUAL: &[Row] = &[
    ("entitytexturefeatures", "Entity Texture Features", "实体纹理特性", "5862"),
    ("entity_texture_features", "Entity Texture Features", "实体纹理特性", "5862"),
    ("entity-model-features", "Entity Model Features", "实体模型特性", "9909"),
    ("entity_model_features", "Entity Model Features", "实体模型特性", "9909"),
    ("3dskinlayers", "3D Skin Layers", "3D 皮肤层", "4618"),
    ("skinlayers3d", "3d-Skin-Layers", "3D 皮肤层", "4618"),
    ("owo-lib", "oωo (owo-lib)", "", "5043"),
    ("owo", "oωo", "", "5043"),
    ("moonlight", "Moonlight Lib", "", "4159"),
    (
        "c2me-fabric",
        "Concurrent Chunk Management Engine",
        "C^2M 引擎",
        "3511",
    ),
    (
        "c2me",
        "Concurrent Chunk Management Engine",
        "C^2M 引擎",
        "3511",
    ),
    ("malilib", "MaLiLib", "", "2298"),
    (
        "timeless-and-classics-zero",
        "Timeless and Classics Zero",
        "永恒枪械工坊：零",
        "14980",
    ),
    ("tacz", "Timeless & Classics Guns: Zero", "永恒枪械工坊：零", "14980"),
    ("euphoria-patches", "Euphoria Patches", "", "12160"),
    ("euphoria_patcher", "Euphoria Patcher", "", "12160"),
    ("fallingleaves", "Falling Leaves", "落叶", "4421"),
    ("athena-ctm", "Athena", "", "9984"),
    ("athena", "Athena", "", "9984"),
    ("antideath-survival-assistant", "AntiDeath-Survival-Assistant", "", "29759"),
    ("asa", "AntiDeath-Survival-Assistant", "", "29759"),
    // 下面这几条是「自动表里有、但键对不上盘上那个 jar」的：要么百科标题带平台
    // 后缀（见 `bare_title`），要么 jar 报的 id/name 与 Modrinth 的 slug 不是同一串。
    ("halfmasa", "Halfmasa", "", "29928"),
    (
        "customskinloader-bootstrap",
        "CustomSkinLoader Bootstrap",
        "万用皮肤补丁",
        "883",
    ),
    ("architectury", "Architectury", "", "3434"),
];

/// 整张表：手写的排前面，再接自动生成的那批。
///
/// 手写优先有两层意思：凡是两边都有的 slug，用一条条对着百科页核过的那行；
/// 以后重跑生成器真把这几条带了回来，也不会在表里出现两份。
fn table() -> &'static [Row] {
    TABLE
        .get_or_init(|| {
            let mut rows: Vec<Row> = MANUAL.to_vec();
            for row in load() {
                if !MANUAL.iter().any(|(key, ..)| *key == row.0) {
                    rows.push(row);
                }
            }
            rows
        })
        .as_slice()
}

fn load() -> Vec<Row> {
    // 解压失败不该让搜索崩掉：退回空表，顶多是中文关键词搜不到，
    // 英文关键词照常能用。
    if PACKED.len() < 4 {
        crate::logging::warn("中文名对照表是空的，模组只能按英文名搜");
        return Vec::new();
    }
    let (head, body) = PACKED.split_at(4);
    let expected = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
    let bytes = match crate::natives::deflate::inflate(body, expected) {
        Ok(bytes) => bytes,
        Err(e) => {
            crate::logging::warn(format!("中文名对照表解不开：{}", e));
            return Vec::new();
        }
    };
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(e) => {
            crate::logging::warn(format!("中文名对照表不是 UTF-8：{}", e));
            return Vec::new();
        }
    };
    // 故意泄一次：这张表要活到进程结束，而 `&str` 得借在一块不动的内存上。
    // 一个启动器一辈子就这么一次，几十 KB，不值得为它引进自引用结构。
    let text: &'static str = Box::leak(text.into_boxed_str());
    text.lines().filter_map(parse_row).collect()
}

/// 拆一行：slug、英文名、中文名、条目号，四段用制表符隔开。
///
/// 中文名那一**段**可以是空的（百科有收录、但那一条的标题本来就是英文），
/// 空段和缺段不是一回事 —— `"a\tb\t\t1234"` 是四段，`"a\tb\t1234"` 只有三段。
fn parse_row(line: &str) -> Option<(&str, &str, &str, &str)> {
    let mut parts = line.split('\t');
    let (Some(slug), Some(title), Some(zh), Some(id)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    if parts.next().is_some() || slug.is_empty() || title.is_empty() {
        return None;
    }
    Some((slug, title, zh, id))
}

/// 中文名 → 英文名。搜索前拿它把中文关键词换成 Modrinth 认的英文名。
pub fn translate(query: &str) -> Option<&'static str> {
    let q = query.trim();
    if q.is_empty() {
        return None;
    }
    table()
        .iter()
        .find(|(_, _, zh, _)| *zh == q)
        .map(|(_, title, _, _)| *title)
}

/// 这个项目在百科上叫什么。
///
/// 百科收了这个模组、但它的标题本来就是英文时，这里返回 `None` ——
/// 那不是「查不到」，只是「没有中文译名」，界面该显示原文而不是空白。
pub fn chinese_name(slug: &str) -> Option<&'static str> {
    let slug = slug.trim();
    table()
        .iter()
        .find(|(key, _, _, _)| *key == slug)
        .map(|(_, _, zh, _)| *zh)
        .filter(|zh| !zh.is_empty())
}

/// 一个 jar 自己声明的身份（id + 英文名）→ 百科上的中文名。
///
/// 列表里的模组是**盘上的 jar**，不是 Modrinth 的搜索结果，手上没有 slug。
/// 所以先用模组 id 当 slug 试（Fabric 的 id 常常就是 Modrinth 的 slug：
/// `sodium`、`fabric-api`、`carpet`），认不出再拿英文名去比表里的标题。
/// 两样都比不上就是「没收录」，界面显示英文名 —— 那不是错，是事实。
pub fn name_of(identity: &crate::modmeta::Identity) -> Option<&'static str> {
    if !identity.id.is_empty()
        && let Some(zh) = chinese_name(&identity.id)
    {
        return Some(zh);
    }
    title_name(&identity.name)
}

/// 按**英文标题**查中文名。
///
/// 表里的标题和 jar 里的 `name` 常常差一点：`Iris Shaders` 对得上，
/// `Just Enough Items (JEI)` 对不上 `Just Enough Items`。所以先比整串，
/// 再比去掉尾部括号之后的那截 —— 括号里多半是缩写，不改变它是哪个模组。
pub fn title_name(title: &str) -> Option<&'static str> {
    let title = title.trim();
    if title.is_empty() {
        return None;
    }
    let exact = table()
        .iter()
        .find(|(_, en, zh, _)| en.eq_ignore_ascii_case(title) && !zh.is_empty())
        .map(|(_, _, zh, _)| *zh);
    if exact.is_some() {
        return exact;
    }
    // 两边都得去括号：表里存的是 `Just Enough Items (JEI)`，jar 里往往只写
    // `Just Enough Items`；也有反过来的。比的是「去掉括号之后是不是同一串」。
    let bare = bare_title(title);
    table()
        .iter()
        .find(|(_, en, zh, _)| bare_title(en).eq_ignore_ascii_case(bare) && !zh.is_empty())
        .map(|(_, _, zh, _)| *zh)
}

/// 去掉标题尾巴上的平台后缀与括号注释，再去掉首尾空白。
///
/// 两种尾巴都要剥，而且顺序固定（先方括号再圆括号）：
///
/// - 方括号是**百科给条目加的平台/来源标记**：`Better Ping Display [Fabric]`
///   对的是盘上那个 `name` 为 `Better Ping Display` 的 jar。表里有 69 行这样。
/// - 圆括号多半是缩写：`Just Enough Items (JEI)` 对 `Just Enough Items`。
///
/// 只在整串比过之后才走这一档，所以 `X` 和 `X [Fabric]` 同时存在时仍然各认各的。
fn bare_title(title: &str) -> &str {
    let mut bare = title.trim();
    if bare.ends_with(']')
        && let Some(open) = bare.rfind('[')
    {
        bare = bare[..open].trim();
    }
    bare.split('(').next().unwrap_or(bare).trim()
}

/// 这个项目在百科上的条目号。
pub fn mcmod_id(slug: &str) -> Option<&'static str> {
    let slug = slug.trim();
    table()
        .iter()
        .find(|(key, _, _, _)| *key == slug)
        .map(|(_, _, _, id)| *id)
}

/// 这个模组在百科上的页面地址。没有收录就是 `None`（界面把那一颗键锁上）。
///
/// 和 [`mcmod_id`] 分开是因为地址格式只该在这一处出现：真换了版式，
/// 改一行就够，不用去界面代码里翻字符串。
pub fn mcmod_page(slug: &str) -> Option<String> {
    mcmod_id(slug).map(|id| format!("https://www.mcmod.cn/class/{}.html", id))
}

/// 一个 jar 自己声明的身份 → 百科页面地址。
///
/// 比 [`mcmod_page`] 多一步：jar 里没有 slug，只有 id 和英文名。id 常常就是
/// slug（`sodium`、`carpet`），对不上再拿英文标题比表里的标题 —— 和
/// [`name_of`] 是同一套认法，只是这里要的是页面而不是译名。
pub fn page_of(identity: &crate::modmeta::Identity) -> Option<String> {
    if !identity.id.is_empty()
        && let Some(page) = mcmod_page(&identity.id)
    {
        return Some(page);
    }
    let title = identity.name.trim();
    if title.is_empty() {
        return None;
    }
    let bare = bare_title(title);
    let id = table()
        .iter()
        .find(|(_, en, _, _)| {
            en.eq_ignore_ascii_case(title) || bare_title(en).eq_ignore_ascii_case(bare)
        })
        .map(|(_, _, _, id)| *id)?;
    Some(format!("https://www.mcmod.cn/class/{}.html", id))
}

/// 把中文名洗成能直接当文件名的样子。
///
/// Windows 的文件名不许出现 `\ / : * ? " < > |`，而百科给的中文名里
/// 常带「A / B」「X：Y」这种并列写法（6192 行里有 44 行如此）。与其因此
/// 整条丢掉中文名，不如把那个符号压成一个空格 —— 玩家看到的还是
/// 「连锁采矿 矿脉矿工」，照样认得出是什么。
pub fn file_label(slug: &str) -> Option<String> {
    let zh = chinese_name(slug)?;
    let cleaned: String = zh
        .chars()
        .map(|c| if ILLEGAL_IN_NAME.contains(&c) { ' ' } else { c })
        .collect();
    let trimmed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    (!trimmed.is_empty()).then_some(trimmed)
}

/// 文件名里不许出现的字符。
const ILLEGAL_IN_NAME: [char; 9] = ['<', '>', ':', '"', '/', '\\', '|', '?', '*'];

/// 表里收了多少条。
pub fn count() -> usize {
    table().len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chinese_name_is_translated_to_its_english_name() {
        assert_eq!(translate("钠"), Some("Sodium"));
        assert_eq!(translate("机械动力"), Some("Create"));
        assert_eq!(translate("  钠  "), Some("Sodium"));
    }

    #[test]
    fn an_english_word_is_left_alone() {
        assert_eq!(translate("Sodium"), None);
        assert_eq!(translate(""), None);
        assert_eq!(translate("   "), None);
    }

    #[test]
    fn a_slug_finds_its_chinese_name_and_wiki_page() {
        assert_eq!(chinese_name("create"), Some("机械动力"));
        assert_eq!(mcmod_id("create"), Some("2021"));
        assert_eq!(chinese_name("  sodium "), Some("钠"));
    }

    #[test]
    fn an_unknown_slug_has_no_chinese_name() {
        assert_eq!(chinese_name("some-mod-that-is-not-listed"), None);
        assert_eq!(mcmod_id(""), None);
    }

    #[test]
    fn a_wiki_page_survives_a_missing_chinese_name() {
        // 百科收了这个模组，但它的标题本来就是英文：四段都在，只有中文名那一段是空的。
        // 这种行必须留下来 —— 它没有译名，可它有页面，详情页靠它摆出百科链接。
        let row = parse_row("fabric-api\tFabric API\t\t3124").expect("空中文名的行不该被丢掉");
        assert_eq!(row, ("fabric-api", "Fabric API", "", "3124"));
    }

    #[test]
    fn a_row_that_lost_a_field_is_dropped() {
        // 空段和缺段不是一回事。少了任何一段都说明这行是坏的，
        // 只把中文名留空才是「有收录、没译名」。
        assert!(
            parse_row("fabric-api\tFabric API\t3124").is_none(),
            "只剩三段"
        );
        assert!(parse_row("\tFabric API\t\t3124").is_none(), "没有 slug");
        assert!(parse_row("fabric-api\t\t\t3124").is_none(), "没有英文名");
        assert!(parse_row("a\tb\tc\td\te").is_none(), "多了一段");
    }

    #[test]
    fn a_listed_mod_without_a_translation_still_keeps_its_page() {
        // 生成器把「没有译名」和「没被收录」分开了：前者留一条空中文名的行。
        // 这里扫一遍真表 —— 表里还没有这种行时是空转，等重新生成后就有东西可查了。
        for (slug, _, zh, id) in table() {
            if !zh.is_empty() {
                continue;
            }
            assert_eq!(chinese_name(slug), None);
            assert_eq!(mcmod_id(slug), Some(*id));
            assert_eq!(file_label(slug), None, "没有中文名就不该改文件名");
        }
    }

    #[test]
    fn every_row_has_a_wiki_id_and_a_usable_name() {
        for (slug, title, zh, id) in table() {
            assert!(!slug.is_empty() && !title.is_empty(), "空条目：{}", slug);
            assert!(
                zh.is_empty() || zh.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)),
                "中文名既不是空的、也没有汉字：{}",
                zh
            );
            assert!(
                !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()),
                "条目号不对：{} → {}",
                slug,
                id
            );
        }
    }

    #[test]
    fn the_hand_written_rows_are_all_usable() {
        assert!(!MANUAL.is_empty());
        for (slug, title, zh, id) in MANUAL {
            assert!(!slug.is_empty() && !title.is_empty(), "空条目：{}", slug);
            assert!(
                zh.is_empty() || zh.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)),
                "中文名既不是空的、也没有汉字：{}",
                zh
            );
            assert!(
                !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()),
                "条目号不对：{} → {}",
                slug,
                id
            );
        }
    }

    #[test]
    fn no_hand_written_row_is_listed_twice() {
        // 手写表和自动表是按 slug 合并的，重名会让「谁优先」变成看运气。
        for (index, (slug, ..)) in MANUAL.iter().enumerate() {
            let repeated = MANUAL[..index].iter().any(|(other, ..)| other == slug);
            assert!(!repeated, "slug 重复：{}", slug);
        }
        let mut seen: Vec<&str> = Vec::new();
        for (slug, ..) in table() {
            assert!(
                !seen.contains(slug),
                "合并后的表里有两条 {}：{}",
                slug,
                slug
            );
            seen.push(slug);
        }
    }

    #[test]
    fn a_hand_written_mod_is_found_by_both_its_slug_and_its_mod_id() {
        // 百科页上这几个是老版本装进来时一个都认不出的：jar 报的 id 和
        // Modrinth 的 slug 不是同一个串（`entity_texture_features` 对
        // `entitytexturefeatures`），所以两行都得在，缺一行就有一边是英文名。
        assert_eq!(chinese_name("entitytexturefeatures"), Some("实体纹理特性"));
        assert_eq!(
            chinese_name("entity_texture_features"),
            Some("实体纹理特性")
        );
        // 落叶有两个百科条目：自动表里的 `fallingleavesforge` 是 Forge 版（4135），
        // 手写这行是 Fabric 版（4421）。别把两个版弄成一页。
        assert_eq!(mcmod_id("fallingleaves"), Some("4421"));
        assert_eq!(mcmod_id("fallingleavesforge"), Some("4135"));
        assert_eq!(mcmod_id("tacz"), Some("14980"));
        assert_eq!(
            mcmod_page("timeless-and-classics-zero").as_deref(),
            Some("https://www.mcmod.cn/class/14980.html")
        );
    }

    #[test]
    fn a_hand_written_row_without_a_translation_keeps_its_page() {
        // `owo-lib` 这类百科标题本来就是英文：认得出页面，但不该把英文名当译名用。
        assert_eq!(chinese_name("owo-lib"), None);
        assert_eq!(chinese_name("owo"), None);
        assert_eq!(mcmod_id("owo-lib"), Some("5043"));
        assert_eq!(file_label("owo-lib"), None);
        let identity = crate::modmeta::Identity {
            id: "owo".to_string(),
            name: "oωo".to_string(),
        };
        assert_eq!(
            page_of(&identity).as_deref(),
            Some("https://www.mcmod.cn/class/5043.html")
        );
    }

    #[test]
    fn a_hand_written_jar_is_recognised_from_its_own_identity() {
        // 盘上那个 jar 只报 id 和英文名，界面拿这两样去查 —— 这才是详情页真正走的路。
        let etf = crate::modmeta::Identity {
            id: "entity_texture_features".to_string(),
            name: "Entity Texture Features".to_string(),
        };
        assert_eq!(name_of(&etf), Some("实体纹理特性"));
        assert_eq!(
            page_of(&etf).as_deref(),
            Some("https://www.mcmod.cn/class/5862.html")
        );
        let tacz = crate::modmeta::Identity {
            id: "tacz".to_string(),
            name: "Timeless & Classics Guns: Zero".to_string(),
        };
        assert_eq!(name_of(&tacz), Some("永恒枪械工坊：零"));
        assert_eq!(
            page_of(&tacz).as_deref(),
            Some("https://www.mcmod.cn/class/14980.html")
        );
        // 中文关键词也得能反查回英文，否则搜索框里打「落叶」搜不到东西。
        assert_eq!(translate("落叶"), Some("Falling Leaves"));
    }
    #[test]
    fn the_eleven_asked_for_mods_are_all_in_the_table() {
        // 这十个是玩家点名要补的（m102060）。逐个钉住，免得哪天有人「顺手清理」
        // 手写表时把它们删掉 —— 那几个 id 和 slug 对不上的项目会当场退回英文名。
        const ASKED: [(&str, &str); 12] = [
            ("entitytexturefeatures", "5862"),
            ("entity-model-features", "9909"),
            ("3dskinlayers", "4618"),
            ("owo-lib", "5043"),
            ("moonlight", "4159"),
            ("c2me-fabric", "3511"),
            ("malilib", "2298"),
            ("timeless-and-classics-zero", "14980"),
            ("euphoria-patches", "12160"),
            ("fallingleaves", "4421"),
            ("athena-ctm", "9984"),
            ("tacz", "14980"),
        ];
        for (slug, id) in ASKED {
            assert_eq!(mcmod_id(slug), Some(id), "{} 不在表里", slug);
            assert_eq!(
                mcmod_page(slug).as_deref(),
                Some(&*format!("https://www.mcmod.cn/class/{}.html", id)),
                "{} 拼错了页面",
                slug
            );
        }
    }
    #[test]
    fn the_packed_table_decodes_to_something_worth_carrying() {
        // 表被压成了二进制，解错一点就会静悄悄地少几行 —— 这里钉住规模。
        assert!(count() >= 2000, "表里只有 {} 条", count());
        assert_eq!(count(), table().len());
    }
    #[test]
    fn the_table_decodes_fast_enough_to_hide_behind_a_search() {
        let started = std::time::Instant::now();
        let rows = load();
        let elapsed = started.elapsed();
        assert!(!rows.is_empty());
        // 解压是懒加载的，只在第一次搜索时跑一次。给一个宽松的上限，
        // 真正要防的是「哪天换成了解析很慢的格式」这种退化。
        assert!(elapsed.as_millis() < 100, "解表花了 {:?}", elapsed);
    }

    #[test]
    fn a_slash_in_the_chinese_name_does_not_break_the_filename() {
        // 「连锁采矿/矿脉矿工」原样拼进路径会变成两级目录，必须换掉
        assert_eq!(
            file_label("veinminer").as_deref(),
            Some("连锁采矿 矿脉矿工")
        );
        assert_eq!(
            file_label("totw-modded").as_deref(),
            Some("旷野之息高塔 再重制")
        );
    }

    #[test]
    fn an_unknown_slug_has_no_file_label() {
        assert_eq!(file_label("some-mod-that-is-not-listed"), None);
        assert_eq!(file_label(""), None);
    }

    #[test]
    fn no_file_label_carries_a_forbidden_character() {
        // 表是脚本生成的，换了抓法就可能混进 `?` `*`。按 Windows 的规矩
        // 整张扫一遍，别等玩家点下载才崩在 curl 上。
        const FORBIDDEN: [char; 9] = ['<', '>', ':', '"', '/', '\\', '|', '?', '*'];
        for (slug, _, _, _) in table() {
            if let Some(label) = file_label(slug) {
                assert!(
                    !label.chars().any(|c| FORBIDDEN.contains(&c)),
                    "{} 的中文名还能当路径用：{}",
                    slug,
                    label
                );
            }
        }
    }

    #[test]
    fn a_mod_id_that_is_also_a_slug_finds_its_chinese_name() {
        // jar 里写的 id 常常就是 Modrinth 的 slug，这条是最顺的那一路。
        let identity = crate::modmeta::Identity {
            id: "sodium".to_string(),
            name: "Sodium".to_string(),
        };
        assert_eq!(name_of(&identity), Some("钠"));
    }

    #[test]
    fn an_id_we_do_not_know_falls_back_to_the_english_title() {
        // 有些模组的 id 是自己起的（`carpetstairsaddition`），表里没有；
        // 但英文标题对得上，还是能认出来。
        let identity = crate::modmeta::Identity {
            id: "carpetstairsaddition".to_string(),
            name: "Carpet".to_string(),
        };
        assert_eq!(name_of(&identity), Some("地毯"));
    }

    #[test]
    fn a_title_with_a_parenthesised_short_name_still_matches() {
        // 表里存的是 `Just Enough Items (JEI)`，jar 里往往只写 `Just Enough Items`。
        assert_eq!(title_name("Just Enough Items"), Some("JEI物品管理器"));
        assert_eq!(title_name("Just Enough Items (JEI)"), Some("JEI物品管理器"));
        assert_eq!(title_name("just enough items"), Some("JEI物品管理器"));
    }

    #[test]
    fn an_unlisted_mod_has_no_title_to_show() {
        assert_eq!(title_name("Some Mod Nobody Indexed"), None);
        assert_eq!(title_name(""), None);
        assert_eq!(
            name_of(&crate::modmeta::Identity {
                id: "some-mod-nobody-indexed".to_string(),
                name: "Some Mod Nobody Indexed".to_string(),
            }),
            None
        );
    }

    #[test]
    fn a_known_id_turns_into_its_wiki_page() {
        // id 就是我们认 slug 的那条路：命中就不用再去看标题。
        let identity = crate::modmeta::Identity {
            id: "sodium".to_string(),
            name: "Sodium".to_string(),
        };
        let page = page_of(&identity).unwrap();
        assert!(page.starts_with("https://www.mcmod.cn/class/"));
        assert!(page.ends_with(".html"));
    }

    #[test]
    fn a_bracketed_wiki_title_still_meets_the_bare_jar_name() {
        // 百科给条目挂平台后缀（`Better Ping Display [Fabric]`），jar 里只写
        // `Better Ping Display`。不剥方括号就永远认不出这一批（表里 69 行）。
        let identity = crate::modmeta::Identity {
            id: "betterpingdisplay".to_string(),
            name: "Better Ping Display".to_string(),
        };
        assert_eq!(
            page_of(&identity).as_deref(),
            Some("https://www.mcmod.cn/class/2950.html")
        );
        assert_eq!(name_of(&identity), Some("更好的延迟显示"));
    }

    #[test]
    fn a_jar_whose_id_is_not_the_slug_is_still_found_by_its_title() {
        // 万用皮肤补丁那份 Universal 包的 `fabric.mod.json` 报的是
        // `customskinloader-bootstrap` / `CustomSkinLoader Bootstrap`，两个键
        // 都对不上百科那行 `customskinloader`；包在里面的真模组 id 是
        // `customskinloader`。手写行把 bootstrap 这个键接上。
        let identity = crate::modmeta::Identity {
            id: "customskinloader-bootstrap".to_string(),
            name: "CustomSkinLoader Bootstrap".to_string(),
        };
        assert_eq!(
            page_of(&identity).as_deref(),
            Some("https://www.mcmod.cn/class/883.html")
        );
        assert_eq!(name_of(&identity), Some("万用皮肤补丁"));
    }

    #[test]
    fn a_mod_without_any_modrinth_page_still_gets_its_wiki_page() {
        // halfmasa 不在 Modrinth 上（搜索 0 命中），但百科有页面。这两件事
        // 互不依赖：Modrinth 那颗键该锁着，百科那颗该亮着。
        let identity = crate::modmeta::Identity {
            id: "halfmasa".to_string(),
            name: "halfmasa".to_string(),
        };
        assert_eq!(
            page_of(&identity).as_deref(),
            Some("https://www.mcmod.cn/class/29928.html")
        );
        // 百科标题本身就是英文，所以没有译名 —— 有页面和有译名是两件事。
        assert_eq!(name_of(&identity), None);
        // `Architectury` 这类：jar 报的 id 是 `architectury`，Modrinth 的 slug
        // 是 `architectury-api`，两边对不上，靠手写行接上。
        let arch = crate::modmeta::Identity {
            id: "architectury".to_string(),
            name: "Architectury".to_string(),
        };
        assert_eq!(
            page_of(&arch).as_deref(),
            Some("https://www.mcmod.cn/class/3434.html")
        );
    }

    #[test]
    fn an_unknown_id_falls_back_to_the_english_title() {
        // `carpetstairsaddition` 表里没有，但标题 `Carpet` 对得上。
        let identity = crate::modmeta::Identity {
            id: "carpetstairsaddition".to_string(),
            name: "Carpet".to_string(),
        };
        assert_eq!(page_of(&identity), mcmod_page("carpet"));
    }

    #[test]
    fn a_mod_nobody_indexed_has_no_wiki_page() {
        let identity = crate::modmeta::Identity {
            id: "some-mod-nobody-indexed".to_string(),
            name: "Some Mod Nobody Indexed".to_string(),
        };
        assert_eq!(page_of(&identity), None);
    }

    #[test]
    fn a_hostile_identity_never_lands_in_the_url() {
        // 地址里的数字是**表里查出来的**，不是从 jar 里拼的。这条测试钉住这一点：
        // 万一以后有人改成「拿 id 拼地址」，这里立刻红。
        for id in [
            "sodium/../../evil",
            "a b",
            "a?x=1",
            "a\"b",
            "https://evil.example",
            "钠锂子",
        ] {
            let identity = crate::modmeta::Identity {
                id: id.to_string(),
                name: id.to_string(),
            };
            if let Some(page) = page_of(&identity) {
                let class = page
                    .strip_prefix("https://www.mcmod.cn/class/")
                    .and_then(|rest| rest.strip_suffix(".html"))
                    .unwrap_or_else(|| panic!("{} 拼出了意外的地址 {}", id, page));
                assert!(
                    !class.is_empty() && class.chars().all(|c| c.is_ascii_digit()),
                    "{} 拼出的页码不是纯数字：{}",
                    id,
                    class
                );
            }
        }
    }

    #[test]
    fn an_empty_identity_never_asks_for_a_page() {
        // 读不出清单的 jar 只剩个文件名，那时 id / name 都可能是空的；
        // 空的 slug 不能拼出一个 `class/.html`。
        let identity = crate::modmeta::Identity {
            id: String::new(),
            name: String::new(),
        };
        assert_eq!(page_of(&identity), None);
    }
}
