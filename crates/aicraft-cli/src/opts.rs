//! 各子命令共用的小工具：取值、游标、Java 版本判定。
//!
//! 这些东西从前散在 main.rs 各处，跟着用到它的命令一起漂。

/// 手动指定的 Java 与版本要求的主版本对不上时怎么处理。
///
/// 单独拎出来是为了能测：这三条判断直接决定「玩家点启动之后游戏能不能起来」。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum JavaMismatch {
    /// 版本正好对得上。
    Fine,
    /// 对不上且没给 --allow-java-mismatch：拒绝启动。
    Refused,
    /// 对不上，但玩家明确要这么用。
    ForcedOn,
}

pub(crate) fn java_mismatch(needed: u32, actual: u32, allow: bool) -> JavaMismatch {
    if needed == actual {
        JavaMismatch::Fine
    } else if allow {
        JavaMismatch::ForcedOn
    } else {
        JavaMismatch::Refused
    }
}

/// 取选项后面的那个值；缺了就当场报错。
///
/// 从前这些位置写的是 `if let Some(v) = args.get(i)`：`--username` 后面忘了
/// 写名字，整条命令会带着默认值继续跑，玩家以为选项生效了，其实一个字都没变。
/// 后面跟的若是另一个选项，也算没给值 —— `--java --dry-run` 不该被当成
/// 「Java 的路径叫 --dry-run」。
pub(crate) fn required_value<'a>(args: &'a [String], i: usize, flag: &str) -> Result<&'a str, i32> {
    match args.get(i) {
        Some(v) if !v.starts_with("--") => Ok(v.as_str()),
        Some(v) => {
            eprintln!("{} 需要一个值，后面跟的是另一个选项 {}", flag, v);
            Err(2)
        }
        None => {
            eprintln!("{} 需要一个值", flag);
            Err(2)
        }
    }
}

/// 命令行选项的游标。
///
/// 从前每个子命令都自己写一遍 `while i < args.len() { match args[i].as_str() { … } }`，
/// 每个取值分支再各写一遍「i += 1、取不到就报错、解析失败就 return 2」。
/// 五份拷贝里只要有一份忘了 `i += 1`，那个选项就会把后面的位置参数一起吃掉 ——
/// 而少走一步只是多循环一次，不会崩，很难在冒烟里发现。
///
/// 现在「取一个值」只有 `value` 一处实现，`positive` 与 `clamped` 都从它派生。
pub(crate) struct Args<'a> {
    items: &'a [String],
    index: usize,
}

impl<'a> Args<'a> {
    pub(crate) fn new(items: &'a [String]) -> Self {
        Args { items, index: 0 }
    }

    /// 当前这一项；返回的引用不绑在游标上，循环里还能接着借它取值。
    pub(crate) fn peek(&self) -> Option<&'a str> {
        self.items.get(self.index).map(|s| s.as_str())
    }

    /// 走过当前这一项。
    pub(crate) fn advance(&mut self) {
        self.index += 1;
    }

    /// 取走当前选项后面的值；缺了就当场报错。
    pub(crate) fn value(&mut self, flag: &str) -> Result<&'a str, i32> {
        self.index += 1;
        required_value(self.items, self.index, flag)
    }

    /// 取一个正整数（并发数、条数这类）。
    pub(crate) fn positive(&mut self, flag: &str) -> Result<usize, i32> {
        let raw = self.value(flag)?;
        match raw.parse::<usize>() {
            Ok(n) if n >= 1 => Ok(n),
            _ => {
                eprintln!("{} 需要正整数，收到的是 {}", flag, raw);
                Err(2)
            }
        }
    }

    /// 取一个落在 `lo..=hi` 里的整数；`unit` 只用于报错时说明单位。
    pub(crate) fn clamped(&mut self, flag: &str, lo: u32, hi: u32, unit: &str) -> Result<u32, i32> {
        let raw = self.value(flag)?;
        match raw.parse::<u32>() {
            Ok(n) if (lo..=hi).contains(&n) => Ok(n),
            _ => {
                eprintln!("{} 需要 {}~{} 之间的整数{}，收到的是 {}", flag, lo, hi, unit, raw);
                Err(2)
            }
        }
    }
}
