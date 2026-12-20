//! 认一认崩溃日志里的「老熟人」。
//!
//! [`crate::modissue`] 管的是加载器拒绝启动那一半（缺前置、版本对不上、重复模组）；
//! 这个模块管另一半：游戏真的跑起来了，然后炸了。这类日志非常吵 —— 一屏堆栈、
//! 几十个异常名字，玩家一个字都读不进去，最后只能放弃。
//!
//! 但真正的原因其实不多。内存爆了、Java 版本不对、两个模组改同一处代码、显卡驱动
//! 没给 OpenGL……每一年翻来覆去就是这十来种，而且每种都有自己独特的痕迹
//! （`OutOfMemoryError` 后面一定跟着 `Java heap space`，注入失败一定带着
//! `Mixin apply for mod`）。认出痕迹就能直接说人话，不用玩家自己去猜。
//!
//! 所以这里是一张表：痕迹 → 一句结论 + 这次能试什么。认不出来就返回 `None`，
//! 界面退回「把原话摆出来」的老路 —— 宁可给原话，也不要瞎猜一个原因。

/// 一条认得的毛病。
struct Sign {
    /// 痕迹。每一条都必须命中；一条里给几个词时，命中任一即可。
    ///
    /// 之所以要「几条都中」而不是「中一条」：`opengl` 这种词在崩溃报告里到处都是，
    /// 单独一个词说明不了任何事。
    need: &'static [&'static [&'static str]],
    /// 一句话结论：这次到底是什么毛病。
    what: &'static str,
    /// 这次具体能试什么，从最该试的开始。
    advice: &'static [&'static str],
}

/// 从一个崩溃现场里读出来的结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
    /// 一句话结论（中文），弹窗标题下面那一行。
    pub what: String,
    /// 这次能试什么。
    pub advice: Vec<String>,
    /// 报告里点名的那个模组 / 实体（`sodium-extra`、`minecraft:armor_stand`）。
    ///
    /// 认不出来就是 `None`。有这个，玩家才知道到底该动哪一个。
    pub blamed: Option<String>,
}

/// 痕迹表。顺序有讲究：越具体、越少见的排前面，先命中的给更准的那句话。
///
/// 为什么 `Mixin` 排在 `NoClassDefFoundError` 前面：注入失败的报告里通常**同时**
/// 带着 `NoClassDefFoundError`（半截代码没进去，类当然找不到），此时说「缺前置」
/// 会把人引到完全错的方向。
const SIGNS: &[Sign] = &[
    Sign {
        need: &[&["outofmemoryerror"], &["heap space"]],
        what: "游戏可用内存耗尽（Java 堆内存溢出）",
        advice: &[
            "请在设置页适当提高分配给游戏的内存后重新启动；建议逐档上调，不宜一次性设为上限。",
            "若已调至本机上限仍然出现，则并非内存分配不足，应减少模组数量、关闭光影，或改用内存占用更低的游戏版本。",
        ],
    },
    Sign {
        need: &[&["unsupportedclassversionerror"]],
        what: "存在以更高 Java 版本编译的模组，当前 Java 运行时无法加载",
        advice: &[
            "请在实例设置中改用更高版本的 Java：1.17 至 1.20.4 建议使用 Java 17，1.20.5 及以后建议使用 Java 21。",
            "更换后仍然出现，说明该模组要求的 Java 版本高于游戏本身，应将其替换为适配当前运行时的版本。",
        ],
    },
    Sign {
        need: &[&["mixin"], &["apply for mod", "apply failed", "injection failure"]],
        what: "模组注入游戏代码时发生冲突，注入未能完成",
        advice: &[
            "报告已指明是哪一份模组的注入失败，请先将该模组从 mods 目录移出后重新启动。",
            "此类冲突源于两个模组修改同一处代码，常见于两个优化类模组，或两个同时修改界面的模组。",
        ],
    },
    Sign {
        need: &[&["nosuchmethoderror", "nosuchfielderror"]],
        what: "模组调用了另一模组中并不存在的方法或字段，双方版本不匹配",
        advice: &[
            "请将相关模组一并更新至同一批次，避免只替换其中一份。",
            "若只打算调整一个，请优先替换被调用的那一方：报错中 `at` 之后的那一层通常即是。",
        ],
    },
    Sign {
        need: &[&["noclassdeffounderror", "classnotfoundexception"]],
        what: "模组所需的类缺失，通常为前置未安装完整或版本不符",
        advice: &[
            "请回到管理页查看「缺失的前置」，安装被指明的项目后重新启动。",
            "若安装后仍然出现，则为前置版本不符，应改用与该模组同一批次的版本。",
        ],
    },
    Sign {
        need: &[&["stackoverflowerror"]],
        what: "模组之间相互调用形成循环，导致栈溢出",
        advice: &[
            "此类问题基本源于两个模组互相修改，请回顾近期安装的模组并逐一移出验证。",
            "若无法判断，可将模组对半拆分后分组启动；通常两轮即可定位到具体的那一份。",
        ],
    },
    Sign {
        need: &[&["ticking entity", "entity being ticked"]],
        what: "某实体在其计时逻辑中抛出异常",
        advice: &[
            "报告已指明该实体及其所属模组，请将该模组移出后再进入存档。",
            "若接近该实体即崩溃，请避免直接进入：重启后朝相反方向移动，或使用备份恢复该存档。",
        ],
    },
    Sign {
        need: &[&["ticking block entity", "block entity being ticked"]],
        what: "某方块实体（容器、熔炉、机器等）在运行时报错",
        advice: &[
            "报告已指明该方块，请将提供该方块的模组移出。",
            "移出后该位置会变为空气，其余内容通常不受影响，仍可正常进入存档。",
        ],
    },
    Sign {
        need: &[&["optifine"], &["sodium", "embeddium"]],
        what: "OptiFine 与 Sodium（或 Embeddium）同时安装",
        advice: &[
            "两者应择一保留：并存不会提升性能，只会互相覆盖渲染实现。",
            "如需光影，请保留 OptiFine；如以帧率为先，请保留 Sodium，光影配合 Iris 使用。",
        ],
    },
    Sign {
        need: &[&["rendering overlay", "rendering screen", "rendering entity in world"]],
        what: "崩溃发生于界面绘制阶段，通常涉及界面或渲染类模组",
        advice: &[
            "请先移出近期安装的界面类模组，例如 HUD、菜单美化、小地图。",
            "若安装了光影或界面美化资源包，请先行全部关闭后再次启动。",
        ],
    },
    Sign {
        need: &[&["nvoglv64", "atio6axx", "nvwgf2umx", "igdumdim", "ig9icd"]],
        what: "显卡驱动在渲染过程中崩溃（堆栈中出现驱动动态库）",
        advice: &[
            "请将显卡驱动更新至最新版本；笔记本电脑应使用厂商官方驱动，而非系统自动推送的版本。",
            "若仍然出现，请关闭光影，并关闭优化类模组中的显卡加速选项后重试。",
        ],
    },
    Sign {
        need: &[&["pixel format not accelerated", "glfw error", "wgl"], &["opengl", "glfw"]],
        what: "无法从显卡驱动获取游戏所需的 OpenGL 支持",
        advice: &[
            "请更新显卡驱动，安装完成后重启系统再试。",
            "双显卡笔记本请在显卡控制面板中将 java 指定为使用独立显卡。",
            "远程桌面、虚拟机与云电脑环境通常不提供 OpenGL，本就不具备运行条件。",
        ],
    },
    Sign {
        need: &[&["accessdeniedexception", "access_violation"]],
        what: "文件读写操作被拒绝",
        advice: &[
            "常见原因为安全软件拦截：请将游戏目录加入白名单，或暂时关闭实时防护后重试。",
            "也可能同一实例同时打开了两个启动器，请关闭另一个后再启动。",
        ],
    },
];

/// 从一段崩溃日志里认出这是哪一类毛病。
///
/// 认不出返回 `None`：那时候「原话」比「瞎猜的结论」有用得多。
pub fn read(text: &str) -> Option<Reading> {
    let hay = text.to_ascii_lowercase();
    SIGNS
        .iter()
        .find(|sign| {
            sign.need
                .iter()
                .all(|alts| alts.iter().any(|needle| hay.contains(needle)))
        })
        .map(|sign| Reading {
            what: sign.what.to_string(),
            advice: sign.advice.iter().map(|line| line.to_string()).collect(),
            blamed: blamed(text),
        })
}

/// 报告里点名的那个东西：模组 id，或者被 tick 的实体 / 方块。
///
/// 崩在模组里的时候，崩溃报告本来就会写清楚是谁 —— `Mixin apply for mod xxx failed`、
/// `Entity Type: minecraft:armor_stand`。把这一段捞出来，玩家才知道该动哪一份。
pub fn blamed(text: &str) -> Option<String> {
    const KEYS: &[&str] = &["Mixin apply for mod ", "Entity Type: ", "Block Entity: "];
    let hay = text.to_ascii_lowercase();
    for key in KEYS {
        let Some(pos) = hay.find(&key.to_ascii_lowercase()) else {
            continue;
        };
        // `to_ascii_lowercase` 不改字节长度，所以两边的下标是同一个位置。
        let rest = &text[pos + key.len()..];
        let token = rest.split_whitespace().next().unwrap_or("");
        let token = token.trim_matches(|c: char| {
            matches!(c, '\'' | '"' | ',' | ';' | ')' | '(')
        });
        if !token.is_empty() {
            return Some(token.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_exhausted_heap_is_recognized() {
        let log = concat!(
            "java.lang.OutOfMemoryError: Java heap space\n",
            "\tat net.minecraft.client.main.Main.main(Main.java:190)\n",
        );
        let reading = read(log).expect("该认出来");
        assert!(reading.what.contains("内存"), "{}", reading.what);
        assert!(!reading.advice.is_empty());
        assert!(reading.blamed.is_none());
    }

    #[test]
    fn a_mixin_failure_names_the_mod() {
        // 这一行就是玩家真正需要的东西：该移走哪一份。
        let log = concat!(
            "[main/ERROR]: Mixin apply for mod sodium-extra failed\n",
            "java.lang.NoClassDefFoundError: net/caffeinemc/mods/sodium/Config\n",
        );
        let reading = read(log).expect("该认出来");
        assert_eq!(reading.blamed.as_deref(), Some("sodium-extra"));
        // 注入失败排在「缺前置」前面：这条日志同时带着 NoClassDefFoundError，
        // 说「缺前置」会把玩家引到完全错的方向。
        assert!(reading.what.contains("冲突"), "{}", reading.what);
    }

    #[test]
    fn a_ticking_entity_names_the_entity() {
        let log = concat!(
            "-- Entity being ticked --\n",
            "Details:\n",
            "\tEntity Type: minecraft:armor_stand (net.minecraft.class_2645)\n",
            "\tat net.minecraft.class_1297.tick(class_1297.java:123)\n",
            "java.lang.NullPointerException: Cannot invoke something\n",
        );
        let reading = read(log).expect("该认出来");
        assert_eq!(reading.blamed.as_deref(), Some("minecraft:armor_stand"));
    }

    #[test]
    fn an_unknown_crash_is_not_guessed() {
        // 认不出就说认不出：这时候原话比瞎猜有用。
        let log = "java.lang.NullPointerException: something odd\n\tat foo.Bar.baz(Bar.java:1)\n";
        assert!(read(log).is_none());
    }

    #[test]
    fn two_renderers_together_are_called_out() {
        let log = "Caused by: optifine.OptiFineTransformationService\n\tat net.caffeinemc.mods.sodium.SodiumClientMod\n";
        let reading = read(log).expect("该认出来");
        assert!(reading.what.contains("OptiFine"), "{}", reading.what);
    }

    #[test]
    fn every_sign_says_something_actionable() {
        // 表里每一条都得有结论、有办法，而且痕迹必须是小写（匹配前统一转小写）。
        for sign in SIGNS {
            assert!(!sign.what.trim().is_empty());
            assert!(!sign.advice.is_empty(), "{} 没有建议", sign.what);
            assert!(
                sign.advice.iter().all(|line| !line.trim().is_empty()),
                "{} 有空白建议",
                sign.what
            );
            assert!(!sign.need.is_empty(), "{} 没有痕迹", sign.what);
            for alts in sign.need {
                assert!(!alts.is_empty());
                for needle in *alts {
                    assert_eq!(*needle, needle.to_ascii_lowercase(), "痕迹要小写：{needle}");
                }
            }
        }
    }
}
