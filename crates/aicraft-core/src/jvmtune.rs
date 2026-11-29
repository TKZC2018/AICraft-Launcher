//! 启动器替玩家补的 JVM 参数。
//!
//! 为什么要有这一层：Minecraft 的版本清单只声明「怎么跑起来」，不声明
//! 「怎么跑得顺」。默认的 G1 参数是给通用 Java 程序调的 —— region 大小按
//! 堆自动推、暂停目标 200ms、新生代让 GC 自己伸缩。这些默认值放到一个
//! 装了四五十个模组、每秒要出上百帧的客户端上，代价是**每次年轻代回收都
//! 会顶一下渲染线程**，表现出来就是帧率忽高忽低、平均帧比别人的低一截。
//!
//! 这里补的是一套被各家启动器反复验证过的客户端参数（PCL、HMCL 用的都是
//! 同一套思路）：把新生代定死在一个够大的比例、把 region 定成 8M、把
//! 暂停目标放宽到 200ms（宁可少停几次、每次多停一点点），再关掉显式 GC
//! 与共享内存计数（`PerfDisableSharedMem`，Windows 上那是个已知的卡顿源）。
//!
//! 三条纪律：
//!
//! 1. **只补玩家没写的那部分**。参数排在 `-Xmx` 之后、清单参数之前，
//!    玩家在设置里填的东西永远排在最后 —— JVM 后写的同名参数覆盖先写的。
//! 2. **按 Java 主版本挑**。`-XX:+UseCompactObjectHeaders` 在 24 之前是
//!    不认识的选项，加进去 JVM 直接起不来；这里只对 24+ 放行。
//! 3. **能关掉**。设置里有一个开关，关掉就回到「只有 -Xmx」的老样子。
//!    替玩家调参可以，替玩家做主不行。

/// 这套参数从哪个 Java 主版本起可用。
///
/// G1 从 Java 7u4 就有，`G1NewSizePercent` 这类实验开关要配
/// `-XX:+UnlockExperimentalVMOptions` 才认 —— 8 / 21 / 25 实测都能起。
/// 真正有门槛的只有压缩对象头。
pub const COMPACT_HEADERS_SINCE: u32 = 24;

/// `-XX:+AlwaysPreTouch` 只在堆不超过这个值时加。
///
/// 它会把 `-Xmx` 那么多页内存**一次性提交并摸一遍**：好处是运行期不再有
/// 缺页中断打断渲染，坏处是启动慢一点、任务管理器里立刻看到整块被占走。
/// 8 GiB 以内这么做是赚的；再往上（手动填了 32G 的玩家）就不划算了，
/// 那点缺页开销远小于把整台机器内存钉死的副作用。
pub const PRETOUCH_UP_TO_MB: u32 = 8192;

/// 没填最小内存时，`-Xms` 该给多少。
///
/// 不给 `-Xms` 的话堆从很小的初始值一路往上长，每长一次都是一次扩容 +
/// 一次完整回收，开服进图那几分钟的卡顿多半来自这里。所以默认把初始堆
/// 直接顶到上限 —— 8 GiB 以内这么干是标准做法。
///
/// 超过 8 GiB 时退一半：手动填了 32G 的玩家，多半机器上还跑着别的东西，
/// 一上来就把 32G 全划给 JVM 会让系统开始换页，反而更慢。
pub fn initial_heap_mb(max_mb: u32) -> u32 {
    if max_mb <= PRETOUCH_UP_TO_MB {
        return max_mb;
    }
    // 一半，再对齐到 512 的倍数，读数好看。
    ((max_mb / 2).saturating_add(256) / 512 * 512).max(512)
}

/// 给这个 Java 版本、这个堆大小挑一套调优参数。
///
/// `java_major` 是**实际要用的那份 Java** 的主版本，不是版本清单要求的
/// 那个 —— 玩家可以钉一个比要求更高的 Java，参数得跟着实际的那份走。
pub fn tuning_args(java_major: u32, max_mb: u32) -> Vec<String> {
    // 顺序就是给 JVM 看的顺序，所以按「先通用、再细调、最后按版本门控」
    // 摆成一串字面量，比一长溜 push 好读，也省得 clippy 念叨。
    let mut args: Vec<String> = vec![
        // G1：Java 9 起是默认，但 8 上还得显式点名。写出来对两边都无害。
        "-XX:+UseG1GC".to_string(),
        // 并行处理引用：模组多的时候 Reference 队列是年轻代回收里的大头。
        "-XX:+ParallelRefProcEnabled".to_string(),
        // 暂停目标放宽：客户端要的是「平均帧高」，不是「单次停顿短」。
        "-XX:MaxGCPauseMillis=200".to_string(),
        // 下面几条 G1 细调在 8 上算实验特性，不解锁就不认。
        "-XX:+UnlockExperimentalVMOptions".to_string(),
        // 有人（模组、某些库）会在代码里直接调 System.gc()，一次就是一次
        // 完整回收。客户端不需要这种「立刻回收」，关掉。
        "-XX:+DisableExplicitGC".to_string(),
    ];
    if max_mb <= PRETOUCH_UP_TO_MB {
        args.push("-XX:+AlwaysPreTouch".to_string());
    }
    // 新生代占堆的比例定死：默认会随负载伸缩，伸缩本身就是一次停顿。
    args.push("-XX:G1NewSizePercent=30".to_string());
    args.push("-XX:G1MaxNewSizePercent=40".to_string());
    // region 大小按堆自动推出来常常是 1~4M，回收时元数据开销偏大。
    args.push("-XX:G1HeapRegionSize=8M".to_string());
    args.push("-XX:G1ReservePercent=20".to_string());
    args.push("-XX:G1HeapWastePercent=5".to_string());
    args.push("-XX:G1MixedGCCountTarget=4".to_string());
    args.push("-XX:InitiatingHeapOccupancyPercent=15".to_string());
    args.push("-XX:G1MixedGCLiveThresholdPercent=90".to_string());
    args.push("-XX:G1RSetUpdatingPauseTimePercent=5".to_string());
    // 存活对象几乎都是长命的（游戏对象），把 survivor 压小、晋升阈值压到 1。
    args.push("-XX:SurvivorRatio=32".to_string());
    args.push("-XX:MaxTenuringThreshold=1".to_string());
    // Windows 上 perf 数据那块的共享内存是已知卡顿源。
    args.push("-XX:+PerfDisableSharedMem".to_string());
    if java_major >= COMPACT_HEADERS_SINCE {
        args.push("-XX:+UseCompactObjectHeaders".to_string());
    }
    args
}

/// 写进日志的一句话：让玩家一眼看出这次到底带了什么。
///
/// 不把整串参数抄进日志（二十多条，刷屏），只说清「开了没、对着哪个
/// Java 版本开的、有没有压缩对象头」。真要看全文，`--show-cmd` 在。
pub fn describe(java_major: u32, max_mb: u32) -> String {
    let compact = java_major >= COMPACT_HEADERS_SINCE;
    let pretouch = max_mb <= PRETOUCH_UP_TO_MB;
    format!(
        "JVM 调优：G1 + 固定新生代（Java {}，堆 {} MiB{}）",
        java_major,
        max_mb,
        match (compact, pretouch) {
            (true, true) => "，压缩对象头，预触碰内存",
            (true, false) => "，压缩对象头",
            (false, true) => "，预触碰内存",
            (false, false) => "",
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 压缩对象头只能给 24+，给 21 加进去 JVM 会直接拒绝启动。
    #[test]
    fn compact_headers_only_go_to_the_versions_that_know_them() {
        for major in [8u32, 17, 21, 23] {
            let args = tuning_args(major, 4096);
            assert!(
                !args.iter().any(|a| a.contains("UseCompactObjectHeaders")),
                "Java {} 不认识这个选项，加进去就起不来",
                major
            );
        }
        for major in [24u32, 25, 26] {
            let args = tuning_args(major, 4096);
            assert!(
                args.iter().any(|a| a.contains("UseCompactObjectHeaders")),
                "Java {} 该带上压缩对象头",
                major
            );
        }
    }

    /// 堆开得很大时不预触碰：把 32 GiB 一次性钉死，代价比那点缺页大。
    #[test]
    fn a_huge_heap_is_not_pretouched() {
        let small = tuning_args(21, 4096);
        assert!(small.iter().any(|a| a == "-XX:+AlwaysPreTouch"));
        let huge = tuning_args(21, 32 * 1024);
        assert!(!huge.iter().any(|a| a == "-XX:+AlwaysPreTouch"));
    }

    /// 每一份 Java 都得认这套参数，不然「能启动」这件事就没保证。
    #[test]
    fn every_argument_is_a_plain_flag_or_a_number() {
        for major in [8u32, 21, 25] {
            for arg in tuning_args(major, 4096) {
                assert!(arg.starts_with("-XX:"), "{} 不像个 JVM 参数", arg);
                assert!(!arg.contains(' '), "参数里不该有空格：{}", arg);
                assert!(!arg.contains("-Xmx"), "堆大小不归这里管");
            }
        }
    }

    /// 初始堆默认顶到上限，但超大堆只给一半 —— 不然一启动就把整机内存
    /// 划走，系统开始换页。
    #[test]
    fn the_initial_heap_follows_the_ceiling() {
        assert_eq!(initial_heap_mb(4096), 4096);
        assert_eq!(initial_heap_mb(8192), 8192);
        assert_eq!(initial_heap_mb(16384), 8192);
        assert_eq!(initial_heap_mb(32768), 16384);
        // 小堆原样返回，别给一个比上限还大的初始值
        assert_eq!(initial_heap_mb(512), 512);
    }

    /// 说明文字要能对上实际加进去的那几条。
    #[test]
    fn the_note_matches_what_was_actually_added() {
        assert!(describe(25, 4096).contains("压缩对象头"));
        assert!(!describe(21, 4096).contains("压缩对象头"));
        assert!(describe(21, 4096).contains("预触碰内存"));
        assert!(!describe(21, 32 * 1024).contains("预触碰内存"));
    }
}
