//! Java 运行时探测。
//!
//! 版本清单里 `javaVersion.majorVersion` 表示该版本需要的 Java 主版本。
//! 本机同时装了 JDK 8 / 21 / 25，而 1.20.1 要 17、1.12.2 要 8 ——
//! 选错 Java 会直接启动失败，且报错往往很晦涩（`UnsupportedClassVersionError`
//! 或更糟的 `NoClassDefFoundError`）。
//!
//! 探测策略（Windows）：
//! 1. 显式指定的路径（用户在启动器里手选的）。
//! 2. `JAVA_HOME`。
//! 3. PATH 里的 java。
//! 4. 常见安装目录下的 jdk/jre 子目录。
//!
//! 结果带缓存：扫目录很慢，而 Java 安装位置几乎不变。

use std::path::{Path, PathBuf};

/// 一个可用的 Java 运行时。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JavaRuntime {
    /// java/javaw 可执行文件路径。
    pub path: PathBuf,
    /// 主版本号，如 8 / 17 / 21 / 25。
    pub major_version: u32,
    /// 完整版本字符串。
    pub version_string: String,
    /// 是否为 64 位。
    pub is_64bit: bool,
    /// 来源描述，便于在 UI 里展示。
    pub source: String,
}

impl JavaRuntime {
    /// 该运行时能否满足指定主版本要求。
    ///
    /// 判定用「至少」语义：Java 21 可以跑要求 17 的版本。
    /// 唯一的例外是 8 与更高版本不互通，但 Minecraft 的版本要求本身
    /// 就精确到这一层，用 >= 即可。
    pub fn satisfies(&self, required_major: u32) -> bool {
        self.major_version >= required_major
    }

    /// 该运行时是否为 `javapath` 这类符号链接路径。
    ///
    /// Oracle 的 `javapath` 是安装器建的转发链接，随安装/卸载/升级而变动，
    /// 不是稳定的 JDK 实体位置。优先选真实路径可以让「下次启动仍用同一个
    /// Java」这件事更可靠。
    pub fn is_redirector_path(&self) -> bool {
        let lower = self.path.to_string_lossy().to_ascii_lowercase();
        lower.contains("\\javapath\\") || lower.contains("/javapath/")
    }

    pub fn home(&self) -> PathBuf {
        self.path
            .parent()
            .and_then(|bin| bin.parent())
            .map(|home| home.to_path_buf())
            .unwrap_or_else(|| self.path.clone())
    }

    /// 一份给人看的标签：「Java 21 · C:\Program Files\Java\jdk-21」。
    ///
    /// 同一份安装里 `java.exe` 和 `javaw.exe` 各算一个候选，路径不同但
    /// 其实是同一个 JDK，所以展示和去重都按安装目录说话。
    pub fn label(&self) -> String {
        format!("Java {} · {}", self.major_version, self.home().display())
    }
}

/// Java 探测错误。
#[derive(Debug, Clone)]
pub struct JavaError {
    pub message: String,
}

impl std::fmt::Display for JavaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for JavaError {}

/// 把 `javaw.exe` 换成同目录的 `java.exe`。
///
/// 安装器（Forge / NeoForge / 服务端）要把 `-version` 和报错读回来，
/// 而 `javaw` 是窗口子系统、没有标准输出，用它跑只能看到一片空白。
/// 同目录没有 `java.exe` 就原样返回：宁可读不到输出，也别给出一个不存在的路径。
pub fn console_java(path: &Path) -> PathBuf {
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    if !name.eq_ignore_ascii_case("javaw.exe") {
        return path.to_path_buf();
    }
    let sibling = path.with_file_name("java.exe");
    if sibling.is_file() {
        sibling
    } else {
        path.to_path_buf()
    }
}

/// 从 java 可执行文件读取版本信息。
pub fn probe_java(java_path: &Path) -> Option<JavaRuntime> {
    // 一律用同目录的 `java.exe` 去问，哪怕给进来的是 `javaw.exe`。
    // `javaw` 是窗口子系统：装坏了的 JDK（缺 `lib/jvm.cfg`、被搬过家）
    // 会让它弹一个**没有父窗口的错误对话框**，`output()` 于是永远等下去，
    // 整个启动器跟着卡死。`java.exe` 走控制台，同样的错误只是打一行字。
    let probe = console_java(java_path);
    let output = crate::spawn::silent(&probe).arg("-version").output().ok()?;
    // java -version 把版本信息写到 stderr
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let text = if stderr.contains("version") {
        stderr.into_owned()
    } else {
        stdout.into_owned()
    };

    let (major, full) = parse_version_output(&text)?;
    Some(JavaRuntime {
        path: java_path.to_path_buf(),
        major_version: major,
        version_string: full,
        is_64bit: text.contains("64-Bit"),
        source: String::new(),
    })
}

/// 解析 `java -version` 输出，返回 (主版本号, 完整版本串)。
///
/// 两种写法：
///   `java version "1.8.0_451"`  -> 8
///   `openjdk version "17.0.2" 2022-01-18` -> 17
pub fn parse_version_output(text: &str) -> Option<(u32, String)> {
    let start = text.find("version \"")? + "version \"".len();
    let rest = &text[start..];
    let end = rest.find('"')?;
    let full = &rest[..end];

    let mut parts = full.split(['.', '_', '-', '+']);
    let first: u32 = parts.next()?.parse().ok()?;
    // 1.x.y 的老写法
    if first == 1 {
        let second: u32 = parts.next()?.parse().ok()?;
        Some((second, full.to_string()))
    } else {
        Some((first, full.to_string()))
    }
}

/// 候选 Java 的搜索位置。
pub fn candidate_paths() -> Vec<(PathBuf, String)> {
    let mut out: Vec<(PathBuf, String)> = Vec::new();

    // JAVA_HOME
    if let Some(home) = std::env::var_os("JAVA_HOME") {
        let home = PathBuf::from(home);
        for exe in ["javaw.exe", "java.exe"] {
            let p = home.join("bin").join(exe);
            if p.is_file() {
                out.push((p, "JAVA_HOME".to_string()));
            }
        }
    }

    // PATH 里的 java
    for exe in ["javaw.exe", "java.exe"] {
        if let Some(p) = which(exe) {
            out.push((p, "PATH".to_string()));
        }
    }

    // 常见安装目录
    let mut roots: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        for base in [
            r"C:\Program Files\Java",
            r"C:\Program Files\Eclipse Adoptium",
            r"C:\Program Files\Microsoft",
            r"C:\Program Files (x86)\Java",
        ] {
            roots.push(PathBuf::from(base));
        }
        // 用户级 SDK 目录
        if let Some(home) = std::env::var_os("USERPROFILE") {
            roots.push(PathBuf::from(&home).join(".jdks"));
            roots.push(PathBuf::from(&home).join("scoop").join("apps"));
        }
    } else if cfg!(target_os = "macos") {
        roots.push(PathBuf::from("/Library/Java/JavaVirtualMachines"));
        roots.push(PathBuf::from("/usr/libexec/java_home"));
    } else {
        roots.push(PathBuf::from("/usr/lib/jvm"));
    }

    // 启动器自己下过的那几个（见 `crate::javadl`）。
    // 放在常见安装目录之后：玩家自己装的 JDK 优先，我们下的只作补充。
    let managed = crate::javadl::managed_root();
    if managed.is_dir() {
        roots.push(managed);
    }

    for root in roots {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            for exe in ["javaw.exe", "java.exe"] {
                let p = dir.join("bin").join(exe);
                if p.is_file() {
                    out.push((p, format!("扫描位置：{}", root.display())));
                }
            }
            // macOS 的 Contents/Home 结构
            let p = dir.join("Contents/Home/bin/java");
            if p.is_file() {
                out.push((p, "macOS bundle".to_string()));
            }
        }
    }

    out
}

/// 在 PATH 里查找可执行文件。
fn which(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// 探测本机所有 Java，按版本去重后、按版本降序返回。
///
/// 只扫常规位置（JAVA_HOME、PATH、常见安装目录、启动器自己下的那几个）。
/// 玩家手工加过的路径、官方启动器自带的那份都在别处，要一并算进来请用
/// [`detect_all_for`] —— 启动游戏和设置页都该走那一条，否则就会出现
/// 「设置里手动选能用、自动选择找不到」这种自相矛盾。
pub fn detect_all() -> Vec<JavaRuntime> {
    detect_all_for(None, &[])
}

/// 手工加进设置里的 Java，探测结果里给它的来源标签。
pub const MANUAL_SOURCE: &str = "设置中的路径";

/// 官方启动器自带的那份 Java，探测结果里给它的来源标签。
pub const BUNDLED_SOURCE: &str = "官方启动器自带";

/// 探测本机所有 Java，外加「这台机器上确实有、但常规位置扫不到」的那些。
///
/// 两处补充：
///
/// - `game_dir`：官方启动器把 Mojang 自带的运行时下在 `<游戏目录>/runtime/`
///   里，26.x 清单指向的 `java-runtime-epsilon` 就在那儿。不扫这里，玩家
///   明明有这份 Java，「自动选择」也看不见它。
/// - `manual`：设置里记下的手工路径（玩家自己挑过的那几个 JDK）。以前只有
///   设置页的列表认它们，真正启动时却把常规位置重扫一遍，于是「手动选能用、
///   自动选找不到」—— 最气人的那种不一致。
pub fn detect_all_for(game_dir: Option<&Path>, manual: &[PathBuf]) -> Vec<JavaRuntime> {
    // 顺序即优先级：同一个版本撞车时，先探到的那条留下（转发链接除外）。
    // 玩家自己挑过的那份排最前 —— 他选它，多半就是因为别处那份跑不动。
    let mut candidates: Vec<(PathBuf, String)> = Vec::new();
    for path in manual {
        if let Some(path) = normalize_java_path(path) {
            candidates.push((path, MANUAL_SOURCE.to_string()));
        }
    }
    if let Some(game_dir) = game_dir {
        for path in bundled_runtimes(game_dir) {
            candidates.push((path, BUNDLED_SOURCE.to_string()));
        }
    }
    candidates.extend(candidate_paths());

    let mut found = detect_from(candidates);
    found.sort_by_key(|rt| std::cmp::Reverse(rt.major_version));
    found
}

/// 把候选路径逐个问一遍版本，顺手按安装合并。
fn detect_from(candidates: Vec<(PathBuf, String)>) -> Vec<JavaRuntime> {
    let mut found: Vec<JavaRuntime> = Vec::new();
    for (path, source) in candidates {
        let Some(mut rt) = probe_java(&path) else {
            continue;
        };
        rt.source = source;
        merge_one(&mut found, rt);
    }
    found
}

/// 并进列表：同一份 Java 只留一条，转发链接让位真实路径。
///
/// 同一份 Java 会以多种面貌出现：`javaw.exe` 与 `java.exe` 只差文件名；
/// `javapath\javaw.exe` 是转发链接，canonicalize 之后可能指向真实 JDK，
/// 也可能只是同版本的另一处安装。所以按「主版本 + 完整版本串」合并，
/// 比路径可靠得多——路径会被链接、盘符大小写、短名 8.3 搅乱。
fn merge_one(found: &mut Vec<JavaRuntime>, rt: JavaRuntime) {
    let slot = found.iter().position(|k: &JavaRuntime| {
        k.major_version == rt.major_version && k.version_string == rt.version_string
    });
    match slot {
        Some(slot) => {
            // 已有的那条如果是转发链接，就让真实路径顶替它。
            let better = found[slot].is_redirector_path() && !rt.is_redirector_path();
            if better {
                found[slot] = rt;
            }
        }
        None => found.push(rt),
    }
}

/// 把「玩家给的路径」规整成能直接问版本的可执行文件。
///
/// 玩家点「添加 Java 路径」时挑的是 `java.exe`、`javaw.exe`，还是 JDK 根
/// 目录，我们控制不了；设置文件也可能被人手改过。三种写法都认，认不出返回
/// `None`，让调用方跳过而不是报错。
pub fn normalize_java_path(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_path_buf());
    }
    for exe in ["javaw.exe", "java.exe"] {
        let candidate = path.join("bin").join(exe);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// 官方启动器下在 `<游戏目录>/runtime/` 里的那些 Java。
///
/// 布局是 `runtime/<组件>/<平台>/<组件>/bin/java(w).exe`，组件名随版本变
/// （`java-runtime-delta`、`java-runtime-epsilon`…），所以不按名字猜，直接
/// 往下找 `bin/java.exe`，深度封顶，免得在玩家自己塞进去的杂目录里空转。
pub fn bundled_runtimes(game_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    collect_bundled(&game_dir.join("runtime"), 0, &mut out);
    out
}

/// `bundled_runtimes` 的递归部分。
///
/// 见到 `bin` 目录就把里面的可执行文件收下、不再往下走：Java 安装目录底下
/// 还有 `lib`、`conf`、`legal` 一大堆，翻进去只是白费时间。
fn collect_bundled(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    /// 官方布局：`runtime/<组件>/<平台>/<组件>/bin`，最深四层。
    const MAX_DEPTH: usize = 4;
    if depth > MAX_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let is_bin = path
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("bin"));
        if !is_bin {
            collect_bundled(&path, depth + 1, out);
            continue;
        }
        for exe in ["javaw.exe", "java.exe"] {
            let candidate = path.join(exe);
            if candidate.is_file() {
                out.push(candidate);
            }
        }
    }
}

/// 挑选 Java 的结果，附带匹配程度，供上层决定是否提示用户。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JavaChoice {
    /// 主版本号精确匹配。
    Exact,
    /// 用更高版本顶替。Minecraft 的字节码是向后兼容的，
    /// 用 Java 21 跑 Java 17 的目标字节码是可行的；但仍值得提示一次，
    /// 因为少数 mod 会受模块系统/反射限制变化影响。
    Fallback {
        required: u32,
        actual: u32,
    },
}

impl JavaChoice {
    /// 是否需要在下次启动前提示用户。
    pub fn needs_notice(&self) -> bool {
        matches!(self, JavaChoice::Fallback { .. })
    }

    /// 给用户看的一句说明。精确匹配时返回 None。
    pub fn notice(&self) -> Option<String> {
        match self {
            JavaChoice::Exact => None,
            JavaChoice::Fallback { required, actual } => Some(format!(
                "该版本声明需要 Java {}，本机未找到，将使用 Java {} 代替。\n\
                 Minecraft 的字节码向后兼容，通常可以正常启动；\n\
                 若遇到启动失败或模组异常，再单独安装 Java {} 会更稳妥。",
                required, actual, required
            )),
        }
    }
}

/// 挑选满足要求的最佳 Java，并说明匹配程度。
///
/// 策略：
/// 1. 主版本号精确匹配优先（最稳）。
/// 2. 否则取「满足要求的最小版本」顶替——不用 Java 25 去跑要求 17 的版本，
///    版本差越大，模块系统与 mod 兼容性的风险越高。
/// 3. 同版本多个候选时，避开 `javapath` 这类转发链接，优先真实路径。
pub fn pick_java_choice(
    runtimes: &[JavaRuntime],
    required_major: u32,
) -> Option<(&JavaRuntime, JavaChoice)> {
    // 排序辅助：真实路径优先于 javapath 转发链接
    let prefer = |a: &&JavaRuntime, b: &&JavaRuntime| {
        a.is_redirector_path().cmp(&b.is_redirector_path())
    };

    if let Some(exact) = runtimes
        .iter()
        .filter(|r| r.major_version == required_major)
        .min_by(prefer)
    {
        return Some((exact, JavaChoice::Exact));
    }

    let fallback = runtimes
        .iter()
        .filter(|r| r.satisfies(required_major))
        .min_by(|a, b| {
            a.major_version
                .cmp(&b.major_version)
                .then_with(|| prefer(a, b))
        })?;

    Some((
        fallback,
        JavaChoice::Fallback {
            required: required_major,
            actual: fallback.major_version,
        },
    ))
}

/// 挑选满足要求的最佳 Java（只要结果，不要匹配信息）。
pub fn pick_java(runtimes: &[JavaRuntime], required_major: u32) -> Option<&JavaRuntime> {
    pick_java_choice(runtimes, required_major).map(|(rt, _)| rt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_legacy_version_string() {
        let (major, full) = parse_version_output("java version \"1.8.0_451\"").unwrap();
        assert_eq!(major, 8);
        assert_eq!(full, "1.8.0_451");
    }

    #[test]
    fn parses_modern_version_string() {
        let text = "openjdk version \"17.0.2\" 2022-01-18\nOpenJDK Runtime Environment";
        let (major, full) = parse_version_output(text).unwrap();
        assert_eq!(major, 17);
        assert_eq!(full, "17.0.2");
    }

    #[test]
    fn parses_java21_and_25() {
        assert_eq!(
            parse_version_output("openjdk version \"21.0.1\" 2023-10-17").unwrap().0,
            21
        );
        assert_eq!(
            parse_version_output("java version \"25.0.4\" 2026-07-21 LTS").unwrap().0,
            25
        );
    }

    #[test]
    fn detects_64bit() {
        let text = "java version \"17.0.2\" 2022-01-18\nJava HotSpot(TM) 64-Bit Server VM";
        // parse_version_output 只处理版本，位数判断在 probe_java 里
        assert!(text.contains("64-Bit"));
        assert_eq!(parse_version_output(text).unwrap().0, 17);
    }

    fn rt(major: u32) -> JavaRuntime {
        JavaRuntime {
            path: PathBuf::from(format!("java{}.exe", major)),
            major_version: major,
            version_string: format!("{}.0", major),
            is_64bit: true,
            source: "test".into(),
        }
    }

    #[test]
    fn satisfies_uses_at_least_semantics() {
        assert!(rt(21).satisfies(17));
        assert!(rt(17).satisfies(17));
        assert!(!rt(8).satisfies(17));
    }

    #[test]
    fn pick_prefers_exact_match() {
        let list = vec![rt(25), rt(21), rt(17), rt(8)];
        assert_eq!(pick_java(&list, 17).unwrap().major_version, 17);
        assert_eq!(pick_java(&list, 21).unwrap().major_version, 21);
    }

    #[test]
    fn pick_falls_back_to_minimum_satisfying() {
        let list = vec![rt(25), rt(21)];
        // 要 17，没有精确匹配，选 21 而不是 25
        assert_eq!(pick_java(&list, 17).unwrap().major_version, 21);
    }

    #[test]
    fn pick_returns_none_when_too_old() {
        let list = vec![rt(8)];
        assert!(pick_java(&list, 17).is_none());
    }

    #[test]
    fn exact_match_reports_no_notice() {
        let list = vec![rt(25), rt(21), rt(17), rt(8)];
        let (r, choice) = pick_java_choice(&list, 17).unwrap();
        assert_eq!(r.major_version, 17);
        assert_eq!(choice, JavaChoice::Exact);
        assert!(!choice.needs_notice());
        assert!(choice.notice().is_none());
    }

    #[test]
    fn fallback_reports_notice() {
        let list = vec![rt(25), rt(21)];
        let (r, choice) = pick_java_choice(&list, 17).unwrap();
        assert_eq!(r.major_version, 21, "应选满足要求的最小版本");
        assert_eq!(
            choice,
            JavaChoice::Fallback {
                required: 17,
                actual: 21
            }
        );
        assert!(choice.needs_notice());
        let notice = choice.notice().unwrap();
        assert!(notice.contains("Java 17"));
        assert!(notice.contains("Java 21"));
    }

    /// 本机真实情况：有 8/21/25，缺 17。
    #[test]
    fn real_machine_scenario() {
        let list = vec![rt(25), rt(21), rt(8)];
        // 1.12.2 要 8
        assert_eq!(pick_java_choice(&list, 8).unwrap().1, JavaChoice::Exact);
        // 1.20.1 要 17 -> 用 21 顶替，需提示
        let (r, c) = pick_java_choice(&list, 17).unwrap();
        assert_eq!(r.major_version, 21);
        assert!(c.needs_notice());
        // 1.21 要 21
        assert_eq!(pick_java_choice(&list, 21).unwrap().1, JavaChoice::Exact);
        // 26.x 要 25
        assert_eq!(pick_java_choice(&list, 25).unwrap().1, JavaChoice::Exact);
    }

    #[test]
    fn prefers_real_path_over_javapath() {
        let mut redirector = rt(25);
        redirector.path = PathBuf::from(
            r"C:\PROGRAM FILES\COMMON FILES\ORACLE\JAVA\JAVAPATH\javaw.exe",
        );
        assert!(redirector.is_redirector_path());

        let mut real = rt(25);
        real.path = PathBuf::from(r"C:\Program Files\Java\jdk-25.0.4\bin\javaw.exe");
        assert!(!real.is_redirector_path());

        // 顺序里 javapath 在前，但应选中真实路径
        let list = vec![redirector, real.clone()];
        let (r, _) = pick_java_choice(&list, 25).unwrap();
        assert_eq!(r.path, real.path);
    }

    #[test]
    fn a_jdk_root_is_as_good_as_its_executable() {
        let dir = crate::testutil::fresh_dir("javanorm");
        // 目录还没建出 bin：认不出来，跳过而不是报错
        assert!(normalize_java_path(&dir).is_none());

        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        // 只放 java.exe 时挑它
        std::fs::write(bin.join("java.exe"), b"").unwrap();
        assert_eq!(
            normalize_java_path(&dir).unwrap(),
            bin.join("java.exe"),
            "给 JDK 根目录时要补出 bin/java.exe"
        );
        // 两个都在时优先 javaw.exe —— 和扫描那边的口径一致
        std::fs::write(bin.join("javaw.exe"), b"").unwrap();
        assert_eq!(normalize_java_path(&dir).unwrap(), bin.join("javaw.exe"));
        // 直接给可执行文件就原样用
        assert_eq!(
            normalize_java_path(&bin.join("java.exe")).unwrap(),
            bin.join("java.exe")
        );
    }

    #[test]
    fn the_official_runtimes_are_found_wherever_mojang_put_them() {
        let dir = crate::testutil::fresh_dir("javabundled");
        let game = dir.join("game");
        // 官方布局：runtime/<组件>/<平台>/<组件>/bin/java.exe
        let nested = game.join("runtime/java-runtime-epsilon/windows-x64/java-runtime-epsilon/bin");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("java.exe"), b"").unwrap();
        // 另一份带 javaw 的（Delta 那代）
        let delta = game.join("runtime/java-runtime-delta/windows-x64/java-runtime-delta/bin");
        std::fs::create_dir_all(&delta).unwrap();
        std::fs::write(delta.join("javaw.exe"), b"").unwrap();
        // 陷阱：不在 bin/ 里的同名文件不算 Java
        std::fs::write(game.join("runtime/java.exe"), b"").unwrap();

        let mut found = bundled_runtimes(&game);
        found.sort();
        let mut want = vec![nested.join("java.exe"), delta.join("javaw.exe")];
        want.sort();
        assert_eq!(found, want);
        // 没有 runtime 目录时安静地返回空表
        assert!(bundled_runtimes(&dir.join("nope")).is_empty());
    }

    #[test]
    fn a_hand_picked_java_wins_over_the_one_found_by_scanning() {
        // 手工路径排在最前面：同版本撞车时，玩家自己选的那份不能被顶掉。
        let mut found = Vec::new();
        let mut manual = rt(21);
        manual.path = PathBuf::from(r"D:\Java\jdk-21\bin\javaw.exe");
        manual.source = MANUAL_SOURCE.to_string();
        merge_one(&mut found, manual.clone());
        merge_one(&mut found, rt(21));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, manual.path);
        // 不同版本的照常各占一行，并且不会被降序打乱以外的东西动到
        merge_one(&mut found, rt(17));
        assert_eq!(found.len(), 2);
    }
}
