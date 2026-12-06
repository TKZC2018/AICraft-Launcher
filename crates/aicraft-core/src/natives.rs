//! natives 解压。
//!
//! Minecraft 的平台本地库（`.dll` / `.so` / `.dylib`）打包在若干 jar 里，
//! 启动前必须解压到一个目录，并通过 `-Djava.library.path` 指过去。
//! 不解压就会出现：
//!
//! ```text
//! java.lang.UnsatisfiedLinkError: Failed to locate library: lwjgl.dll
//! ```
//!
//! 实现上不引入 zip crate（本机 cargo 拉不到依赖），而是自带一个
//! 只读的 ZIP 解析器。只需要支持「遍历中央目录 + stored/deflate 解压」，
//! 其中 deflate 用纯 Rust 实现。
//!
//! 注意 ZIP 的两处细节：
//! - 文件名编码可能是 CP437 或 UTF-8，这里只关心 `.dll` 后缀，按字节比即可。
//! - natives jar 里通常带 `META-INF/`，清单要求排除（`extract.exclude`）。

use crate::logging;
use std::collections::HashMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// 单个条目允许的压缩后大小。
///
/// 中央目录里的长度是文件自己写的，不可信：先拿它去 `vec![0; n]` 分配，
/// 一个写着 4 GiB 的假 jar 就能让进程在分配那一步直接 abort（Rust 的
/// 分配失败是 abort，不是 Error）。所以先跟真实文件长度比，再压一道硬上限。
pub const MAX_ENTRY_BYTES: u64 = 256 * 1024 * 1024;

/// 中央目录允许的最大长度（目录本身不该有几十 MB）。
const MAX_CENTRAL_DIRECTORY: usize = 64 * 1024 * 1024;

/// 解压 natives 时单条允许的大小。
///
/// 本地库最大的也就是 lwjgl 那几个，几 MB 而已。一个 jar 里塞 256 MB 的 dll
/// 只可能是坏包或者恶意包，没必要为它把内存顶上去。
const MAX_NATIVE_BYTES: u64 = 32 * 1024 * 1024;

/// CRC-32（IEEE 802.3 多项式，ZIP 用的就是这个）。
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// 解压结果。
#[derive(Debug, Default)]
pub struct ExtractReport {
    /// 成功写出的文件数。
    pub extracted: usize,
    /// 因排除规则跳过的条目数。
    pub skipped: usize,
    /// 覆盖的已有文件数。
    pub overwritten: usize,
}

/// 解压一组 natives jar 到目标目录。
///
/// `sources` 里每个元素是 (jar 路径, 需要排除的路径前缀)。
pub fn extract_natives(
    sources: &[(PathBuf, Vec<String>)],
    target_dir: &Path,
) -> io::Result<ExtractReport> {
    fs::create_dir_all(target_dir)?;
    let mut report = ExtractReport::default();
    // 解压是「压平」的：`a/lwjgl.dll` 与 `b/lwjgl.dll` 会落到同一个文件名上。
    // 后写的那份赢，这没法避免；但至少要留一行记录，否则将来有人发现
    // 「明明是 B 版本的库，游戏起来却是 A」时无从查起。
    let mut written: HashMap<String, PathBuf> = HashMap::new();

    for (jar, excludes) in sources {
        if !jar.is_file() {
            // 库文件缺失时跳过，由上层决定是否报错
            continue;
        }
        let entries = read_zip_entries(jar)?;

        for entry in entries {
            if entry.is_dir {
                continue;
            }
            // 平台过滤：只要本地库与常见配置文件
            if !is_native_payload(&entry.name) {
                continue;
            }
            if excludes.iter().any(|prefix| entry.name.starts_with(prefix)) {
                report.skipped += 1;
                continue;
            }
            // 只取文件名，防止路径穿越
            let file_name = match Path::new(&entry.name).file_name() {
                Some(f) => f,
                None => continue,
            };
            let dest = target_dir.join(file_name);

            let data = entry.read_data_within(jar, MAX_NATIVE_BYTES)?;
            // Windows 的文件名不分大小写，`Foo.dll` 与 `foo.dll` 是同一个文件
            let key = file_name.to_string_lossy().to_ascii_lowercase();
            let first_seen = written.get(&key).cloned();
            written.entry(key).or_insert_with(|| jar.clone());
            let existed = dest.exists();
            // 本地库常被多个 jar 重复携带（如 lwjgl 与 lwjgl-glfw），
            // 内容相同就跳过，避免无谓的写盘。
            //
            // **不能只比长度**：同名却换了版本的 dll 长度也常常撞上，
            // 那样会把旧的那份留在盘上，游戏起来还是老的库，查起来要命。
            if existed {
                if let Ok(meta) = fs::metadata(&dest) {
                    if meta.len() == data.len() as u64
                        && fs::read(&dest).map(|old| old == data).unwrap_or(false)
                    {
                        continue;
                    }
                }
                report.overwritten += 1;
                if let Some(first) = first_seen {
                    logging::warn(format!(
                        "{}: 这一份库被两个 jar 各带了一次（{} 与 {}），内容不一样，留下的是后者的",
                        file_name.to_string_lossy(),
                        first.display(),
                        jar.display()
                    ));
                }
            }
            fs::write(&dest, &data)?;
            report.extracted += 1;
        }
    }

    Ok(report)
}

/// 判断 ZIP 条目是否是启动时需要的本地库文件。
fn is_native_payload(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    // 排除目录标记
    if lower.ends_with('/') {
        return false;
    }
    // 排除元数据
    if lower.starts_with("meta-inf/") {
        return false;
    }
    // 不认 `.exe`：启动器只是把这个目录交给 `java.library.path`，
    // 可执行文件不会因此被加载；而 `natives_present` 也不数它，两边不一致
    // 会出现「目录里只有 exe，却被当成已经解压好了」。真遇到需要 exe 的库，
    // 两处一起加回来。
    lower.ends_with(".dll")
        || lower.ends_with(".so")
        || lower.ends_with(".dylib")
        || lower.ends_with(".jnilib")
}

/// 一个 ZIP 条目（中央目录信息）。
#[derive(Debug, Clone)]
pub struct ZipEntry {
    pub name: String,
    pub compression: u16,
    /// 未压缩内容的 CRC-32，解压后要拿它对一遍。
    pub crc32: u32,
    pub compressed_size: u64,
    pub uncompressed_size: u64,
    pub local_header_offset: u64,
    pub is_dir: bool,
}

impl ZipEntry {
    /// 只为了测试而存在的空条目：给一个名字，其余字段全零。
    ///
    /// 「从一堆条目里认出想要的那一个」这套逻辑散在模组图标和整合包里，
    /// 两边的用例都得先造条目 —— 造法留在这里一份，免得两边各抄一遍
    /// 还要跟着结构体字段一起改。
    #[cfg(test)]
    pub fn stub(name: &str) -> ZipEntry {
        ZipEntry {
            name: name.to_string(),
            compression: 0,
            crc32: 0,
            compressed_size: 0,
            uncompressed_size: 0,
            local_header_offset: 0,
            is_dir: name.ends_with('/'),
        }
    }

    /// 读取该条目的解压后内容。
    pub fn read_data(&self, jar: &Path) -> io::Result<Vec<u8>> {
        self.read_data_within(jar, MAX_ENTRY_BYTES)
    }

    /// 同 [`ZipEntry::read_data`]，但这一条最多允许 `cap` 字节。
    ///
    /// 中央目录里那两个长度都是文件自己写的。只看它们跟真实文件长度对不对得上，
    /// 是拦不住「压缩后 1 KB、解开 4 GB」那种包的 —— 真正的边界得由调用方定，
    /// 它才知道自己愿意为这一条花多少内存。
    pub fn read_data_within(&self, jar: &Path, cap: u64) -> io::Result<Vec<u8>> {
        let cap = cap.min(MAX_ENTRY_BYTES);
        let mut file = fs::File::open(jar)?;
        use std::io::{Seek, SeekFrom};
        let file_len = file.metadata()?.len();
        // 长度来自文件自己的中央目录，先跟真实文件比一遍再拿去分配
        if self.compressed_size > file_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{}: 条目长度 {} 超出文件本身（{} 字节），不像正常的 jar",
                    self.name, self.compressed_size, file_len
                ),
            ));
        }
        if self.compressed_size > cap {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{}: 压缩后 {} 字节，超过这一条能读的 {} 字节",
                    self.name, self.compressed_size, cap
                ),
            ));
        }
        if self.uncompressed_size > cap {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{}: 声明解开后有 {} 字节，超过这一条能读的 {} 字节",
                    self.name, self.uncompressed_size, cap
                ),
            ));
        }
        file.seek(SeekFrom::Start(self.local_header_offset))?;

        // 本地文件头：签名(4) 版本(2) 标志(2) 方法(2) 时间(2) 日期(2)
        //             crc(4) 压缩大小(4) 未压缩大小(4) 文件名长度(2) 扩展长度(2)
        let mut header = [0u8; 30];
        file.read_exact(&mut header)?;
        if &header[0..4] != b"PK\x03\x04" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: 本地文件头签名不匹配", self.name),
            ));
        }
        let name_len = u16::from_le_bytes([header[26], header[27]]) as u64;
        let extra_len = u16::from_le_bytes([header[28], header[29]]) as u64;
        let data_start = self.local_header_offset + 30 + name_len + extra_len;

        file.seek(SeekFrom::Start(data_start))?;
        let mut compressed = vec![0u8; self.compressed_size as usize];
        file.read_exact(&mut compressed)?;

        let data = match self.compression {
            0 => compressed, // stored
            8 => deflate::inflate_within(&compressed, self.uncompressed_size as usize, cap)?,
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{}: 不支持的压缩方法 {}", self.name, other),
                ));
            }
        };

        // 只设上限还不够：坏包可能解出**别的**内容，尺寸校验是拦不住它的。
        // 中央目录里记着 CRC-32，对一遍才知道拿到的是不是本来那一段。
        let actual = crc32(&data);
        if actual != self.crc32 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "{}: 内容校验失败（期望 CRC {:08X}，实际 {:08X}）",
                    self.name, self.crc32, actual
                ),
            ));
        }
        Ok(data)
    }
}

/// 读取 ZIP 的中央目录。
pub fn read_zip_entries(jar: &Path) -> io::Result<Vec<ZipEntry>> {
    let data = fs::read(jar)?;
    parse_zip(&data)
}

/// 从内存中的完整 ZIP 数据解析条目表。
pub fn parse_zip(data: &[u8]) -> io::Result<Vec<ZipEntry>> {
    let (total_entries, cd_offset, _) = find_eocd(data, 0)?;
    parse_central_directory(data, cd_offset, total_entries)
}

/// 只读中央目录，不把整个文件读进内存。
///
/// 资源包动辄几百 MB（FaithfulPBR_1024 是 877 MB），为了看一眼 pack.mcmeta
/// 和 pack.png 把整包读进来显然不行。ZIP 的目录在文件尾部，那就只读尾部
/// 那一段：先读最后 64 KiB 找 EOCD，再按它给的偏移量读中央目录。
pub fn read_zip_index(path: &Path) -> io::Result<Vec<ZipEntry>> {
    use std::io::{Read, Seek, SeekFrom};

    let mut file = fs::File::open(path)?;
    let len = file.metadata()?.len();
    if len < 22 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "文件太小，不是 ZIP",
        ));
    }
    // 注释最长 65535 字节，加上 EOCD 本身的 22 字节
    let tail_len = len.min(22 + 65535);
    // 尾巴在文件里的起点：EOCD 里记的偏移量相对整个文件，比对时要加回来
    let tail_start = (len - tail_len) as usize;
    let mut tail = vec![0u8; tail_len as usize];
    file.seek(SeekFrom::Start(len - tail_len))?;
    file.read_exact(&mut tail)?;
    // EOCD 里记的偏移量**本来就是相对整个文件**的，不随我们读的是哪一截而变，
    // 所以这里不能再加上尾巴的起点 —— 加了就会指到文件外面去。
    let (total_entries, cd_offset, cd_size) = find_eocd(&tail, tail_start)?;
    if cd_offset as u64 + cd_size as u64 > len {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "中央目录越界"));
    }
    if cd_size > MAX_CENTRAL_DIRECTORY {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("中央目录写着 {} 字节，不正常", cd_size),
        ));
    }
    let mut cd = vec![0u8; cd_size];
    file.seek(SeekFrom::Start(cd_offset as u64))?;
    file.read_exact(&mut cd)?;
    parse_central_directory(&cd, 0, total_entries)
}

/// 找 EOCD（中央目录结尾），返回（条目数，中央目录偏移，中央目录长度）。
///
/// 偏移量相对传入的 data 起点算，调用方自己换算；`base` 是这段 data
/// 在整个文件里的起点（整份读进来时是 0，只读尾部时是尾巴的起点）。
///
/// 判断一个签名是不是真的 EOCD，光看 `PK\x05\x06` 不够：
/// - 注释里可以出现同样的四个字节，作者随手写一句说明就能让扫描选错位置；
/// - 尾部 64 KiB 里塞了另一个 zip（整合包、资源包里很常见）时，内层那个
///   EOCD 会比外层先被扫到。
///
/// 所以要求两件事：一是「EOCD + 22 + 注释长度」正好落在数据末尾（格式规定
/// 真正的结尾标记后面只剩它自己声明的注释）；二是它记的中央目录正好收在
/// 自己身上（`cd_offset + cd_size == base + i`）。第二条是内层 zip 露馅的
/// 地方：它的偏移量是相对内层自己算的，落不到外层 EOCD 的位置上。
///
/// 万一有包因为前置了别的数据而算不准第二条，仍然允许退回第一条 ——
/// 严格判据找不到时，选第一个「注释收在末尾」的候选，总比直接判死好。
fn find_eocd(data: &[u8], base: usize) -> io::Result<(usize, usize, usize)> {
    if data.len() < 22 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "文件太小，不是 ZIP",
        ));
    }
    let mut exact = None;
    let mut loose = None;
    let min_pos = data.len().saturating_sub(22 + 65535);
    let mut i = data.len() - 22;
    loop {
        if &data[i..i + 4] == b"PK\x05\x06" {
            let comment_len = u16::from_le_bytes([data[i + 20], data[i + 21]]) as usize;
            if i + 22 + comment_len == data.len() {
                let cd_size =
                    u32::from_le_bytes([data[i + 12], data[i + 13], data[i + 14], data[i + 15]])
                        as usize;
                let cd_offset =
                    u32::from_le_bytes([data[i + 16], data[i + 17], data[i + 18], data[i + 19]])
                        as usize;
                if cd_offset.saturating_add(cd_size) == base + i {
                    exact = Some(i);
                    break;
                }
                if loose.is_none() {
                    loose = Some(i);
                }
            }
        }
        if i == min_pos {
            break;
        }
        i -= 1;
    }
    let eocd = exact
        .or(loose)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "找不到 ZIP 中央目录结尾标记"))?;

    let total_entries = u16::from_le_bytes([data[eocd + 10], data[eocd + 11]]) as usize;
    let cd_size = u32::from_le_bytes([
        data[eocd + 12],
        data[eocd + 13],
        data[eocd + 14],
        data[eocd + 15],
    ]) as usize;
    let cd_offset = u32::from_le_bytes([
        data[eocd + 16],
        data[eocd + 17],
        data[eocd + 18],
        data[eocd + 19],
    ]) as usize;

    // 这三处是 ZIP64 的「我放不下，去别处看」占位符。真的 ZIP64 文件会
    // 在附近放一条 ZIP64 EOCD，我们没解析它 —— 与其让后面报「超出文件本身」
    // 或「提前结束」这种对玩家毫无意义的错，不如直接说清楚。
    if total_entries == 0xFFFF || cd_size == 0xFFFF_FFFF || cd_offset == 0xFFFF_FFFF {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "这是 ZIP64 格式的包，现在还不支持（多半是超过 4 GB 的整合包）",
        ));
    }
    Ok((total_entries, cd_offset, cd_size))
}

/// 从一段以中央目录开头的字节里逐个解析条目。
///
/// EOCD 里记的条目数同样不可信：`Vec::with_capacity(总条目数)` 会直接按它
/// 分配，写个 65535 的无害，但配合假数据就能把内存顶上去。所以先拿
/// 「目录长度 / 每条最小 46 字节」算一个上限，实际能解析多少再说多少。
///
/// 中途解析不下去时**不再静默截断**：坏掉的目录当成「这不是个正常 ZIP」
/// 报出去，而不是返回一份看起来完好的半截列表 —— 上层拿它去挨个读条目，
/// 只会拿到一堆莫名其妙的 I/O 错误。
fn parse_central_directory(
    data: &[u8],
    mut pos: usize,
    total_entries: usize,
) -> io::Result<Vec<ZipEntry>> {
    let ceiling = (data.len().saturating_sub(pos) / 46).max(1);
    let mut entries = Vec::with_capacity(total_entries.min(ceiling));

    for _ in 0..total_entries {
        if pos + 46 > data.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "中央目录在 {} 条之后提前结束（声称 {} 条）",
                    entries.len(),
                    total_entries
                ),
            ));
        }
        if &data[pos..pos + 4] != b"PK\x01\x02" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("中央目录第 {} 条的签名不对", entries.len() + 1),
            ));
        }
        let compression = u16::from_le_bytes([data[pos + 10], data[pos + 11]]);
        let crc = u32::from_le_bytes([
            data[pos + 16],
            data[pos + 17],
            data[pos + 18],
            data[pos + 19],
        ]);
        let compressed_size = u32::from_le_bytes([
            data[pos + 20],
            data[pos + 21],
            data[pos + 22],
            data[pos + 23],
        ]) as u64;
        let uncompressed_size = u32::from_le_bytes([
            data[pos + 24],
            data[pos + 25],
            data[pos + 26],
            data[pos + 27],
        ]) as u64;
        let name_len = u16::from_le_bytes([data[pos + 28], data[pos + 29]]) as usize;
        let extra_len = u16::from_le_bytes([data[pos + 30], data[pos + 31]]) as usize;
        let comment_len = u16::from_le_bytes([data[pos + 32], data[pos + 33]]) as usize;
        let local_header_offset = u32::from_le_bytes([
            data[pos + 42],
            data[pos + 43],
            data[pos + 44],
            data[pos + 45],
        ]) as u64;

        let name_start = pos + 46;
        let name_end = name_start + name_len;
        if name_end > data.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "中央目录里的文件名越过了目录末尾",
            ));
        }
        let name = String::from_utf8_lossy(&data[name_start..name_end]).into_owned();
        let is_dir = name.ends_with('/');

        entries.push(ZipEntry {
            name,
            compression,
            crc32: crc,
            compressed_size,
            uncompressed_size,
            local_header_offset,
            is_dir,
        });

        let next = name_end + extra_len + comment_len;
        if next > data.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "中央目录第 {} 条的扩展字段或注释越过了目录末尾",
                    entries.len()
                ),
            ));
        }
        pos = next;
    }

    Ok(entries)
}

/// 判断某个 natives 目标目录里是否已经有可用文件。
pub fn natives_present(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|e| {
        e.path()
            .extension()
            .and_then(|x| x.to_str())
            .map(|x| matches!(x, "dll" | "so" | "dylib" | "jnilib"))
            .unwrap_or(false)
    })
}

/// 最小的 DEFLATE 解压实现（RFC 1951）。
pub mod deflate {
    use std::io;

    /// 解压原始 deflate 流。
    ///
    /// `expected` 是文件头里写的解压后长度，**只是预分配的提示，不是事实**。
    /// 一个写着 4 GiB 的假条目如果被当成真话，`Vec::with_capacity` 那一步就会
    /// 直接 abort（Rust 的分配失败不是可捕获的错误）。所以：
    ///
    /// - 预分配量先压到 [`super::MAX_ENTRY_BYTES`] 以内；
    /// - 解压过程中每块都看一眼，超过上限就报错停下，绝不无限往下 push。
    pub fn inflate(input: &[u8], expected: usize) -> io::Result<Vec<u8>> {
        inflate_within(input, expected, super::MAX_ENTRY_BYTES)
    }

    /// 同 [`inflate`]，但解压结果不超过 `cap` 字节。
    ///
    /// 调用方读的是元数据、图标、清单这类「本来就该很小」的东西，用不上
    /// 256 MB 的额度；给它一个自己的上限，坏包最多撑到那儿。
    pub fn inflate_within(input: &[u8], expected: usize, cap: u64) -> io::Result<Vec<u8>> {
        let cap = cap.min(super::MAX_ENTRY_BYTES) as usize;
        // 0 表示「条目没写解压后大小」（流式写入的包会这样），
        // 这时只能退回上限，不能当成「一个字节都不许有」。
        let limit = if expected == 0 {
            cap
        } else {
            expected.min(cap)
        };
        let mut out = Vec::with_capacity(limit.clamp(64, 1 << 20));
        let mut br = BitReader::new(input);

        loop {
            let is_final = br.bits(1)?;
            let block_type = br.bits(2)?;
            match block_type {
                0 => inflate_stored(&mut br, &mut out, limit)?,
                1 => inflate_fixed(&mut br, &mut out, limit)?,
                2 => inflate_dynamic(&mut br, &mut out, limit)?,
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "非法的 deflate 块类型",
                    ));
                }
            }
            if out.len() > limit {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("解压结果超过声明的 {} 字节", limit),
                ));
            }
            if is_final == 1 {
                break;
            }
        }
        Ok(out)
    }

    struct BitReader<'a> {
        data: &'a [u8],
        pos: usize,
        bit_buf: u32,
        bit_count: u32,
    }

    impl<'a> BitReader<'a> {
        fn new(data: &'a [u8]) -> Self {
            BitReader {
                data,
                pos: 0,
                bit_buf: 0,
                bit_count: 0,
            }
        }

        fn bits(&mut self, n: u32) -> io::Result<u32> {
            while self.bit_count < n {
                let byte = *self.data.get(self.pos).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::UnexpectedEof, "deflate 数据提前结束")
                })?;
                self.pos += 1;
                self.bit_buf |= (byte as u32) << self.bit_count;
                self.bit_count += 8;
            }
            let mask = if n == 32 { u32::MAX } else { (1u32 << n) - 1 };
            let value = self.bit_buf & mask;
            self.bit_buf >>= n;
            self.bit_count -= n;
            Ok(value)
        }

        /// 对齐到字节边界（stored 块要求）。
        ///
        /// 位缓冲里可能已经预读了若干整字节，它们对应的 `pos` 已经被推进，
        /// 因此这里要把这些字节「退回」给 `pos`，否则会跳过数据。
        fn align_byte(&mut self) {
            let drop = self.bit_count % 8;
            self.bit_buf >>= drop;
            self.bit_count -= drop;
            self.pos -= (self.bit_count / 8) as usize;
            self.bit_buf = 0;
            self.bit_count = 0;
        }

        /// 在字节边界上直接读一个小端 u16。
        ///
        /// stored 块里的 LEN / NLEN 是对齐后的整字，若走 `bits()` 会把
        /// 字节拆进位缓冲，后续再对齐就会错位。
        fn read_u16_aligned(&mut self) -> io::Result<u16> {
            debug_assert_eq!(self.bit_count, 0);
            let lo = *self
                .data
                .get(self.pos)
                .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "stored 块长度缺失"))?;
            let hi = *self
                .data
                .get(self.pos + 1)
                .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "stored 块长度缺失"))?;
            self.pos += 2;
            Ok(u16::from_le_bytes([lo, hi]))
        }

        fn read_bytes(&mut self, n: usize) -> io::Result<&'a [u8]> {
            self.align_byte();
            let start = self.pos;
            let end = start + n;
            if end > self.data.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "stored 块数据不足",
                ));
            }
            self.pos = end;
            self.bit_buf = 0;
            self.bit_count = 0;
            Ok(&self.data[start..end])
        }
    }

    fn inflate_stored(br: &mut BitReader, out: &mut Vec<u8>, limit: usize) -> io::Result<()> {
        br.align_byte();
        let len = br.read_u16_aligned()? as usize;
        let nlen = br.read_u16_aligned()? as usize;
        if out.len() + len > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("解压结果超过声明的 {} 字节", limit),
            ));
        }
        if len != (!nlen & 0xFFFF) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "stored 块长度校验失败",
            ));
        }
        let bytes = br.read_bytes(len)?;
        out.extend_from_slice(bytes);
        Ok(())
    }

    /// 哈夫曼表：用「计数 + 符号序列」的规范形式。
    struct Huffman {
        counts: [u16; 16],
        symbols: Vec<u16>,
    }

    impl Huffman {
        fn from_lengths(lengths: &[u8]) -> Self {
            let mut counts = [0u16; 16];
            for &l in lengths {
                counts[l as usize] += 1;
            }
            counts[0] = 0;

            let mut offsets = [0u16; 16];
            for i in 1..16 {
                offsets[i] = offsets[i - 1] + counts[i - 1];
            }

            let mut symbols = vec![0u16; lengths.len()];
            for (symbol, &l) in lengths.iter().enumerate() {
                if l != 0 {
                    symbols[offsets[l as usize] as usize] = symbol as u16;
                    offsets[l as usize] += 1;
                }
            }

            Huffman { counts, symbols }
        }

        fn decode(&self, br: &mut BitReader) -> io::Result<u16> {
            let mut code: i32 = 0;
            let mut first: i32 = 0;
            let mut index: i32 = 0;
            for len in 1..16 {
                code |= br.bits(1)? as i32;
                let count = self.counts[len] as i32;
                if code - count < first {
                    let idx = (index + (code - first)) as usize;
                    return self.symbols.get(idx).copied().ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "哈夫曼符号越界")
                    });
                }
                index += count;
                first += count;
                first <<= 1;
                code <<= 1;
            }
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "哈夫曼码无法解码",
            ))
        }
    }

    const LENGTH_BASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LENGTH_EXTRA: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];

    fn inflate_block(
        br: &mut BitReader,
        out: &mut Vec<u8>,
        lit: &Huffman,
        dist: &Huffman,
        limit: usize,
    ) -> io::Result<()> {
        loop {
            // 每解一个符号就查一次。一次匹配最多产 258 字节，所以真正
            // 越过上限的部分不超过那一个匹配的长度 —— 不是「一点」那么含糊。
            if out.len() > limit {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("解压结果超过声明的 {} 字节", limit),
                ));
            }
            let symbol = lit.decode(br)?;
            if symbol < 256 {
                out.push(symbol as u8);
            } else if symbol == 256 {
                return Ok(());
            } else {
                let idx = (symbol - 257) as usize;
                if idx >= LENGTH_BASE.len() {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "长度码越界"));
                }
                let mut length = LENGTH_BASE[idx] as usize;
                let extra = LENGTH_EXTRA[idx];
                if extra > 0 {
                    length += br.bits(extra as u32)? as usize;
                }

                let dist_symbol = dist.decode(br)? as usize;
                if dist_symbol >= DIST_BASE.len() {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "距离码越界"));
                }
                let mut distance = DIST_BASE[dist_symbol] as usize;
                let extra = DIST_EXTRA[dist_symbol];
                if extra > 0 {
                    distance += br.bits(extra as u32)? as usize;
                }
                if distance > out.len() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "回溯距离超出已解压数据",
                    ));
                }
                // 逐字节复制（允许重叠）
                let start = out.len() - distance;
                for i in 0..length {
                    let byte = out[start + i];
                    out.push(byte);
                }
            }
        }
    }

    fn inflate_fixed(br: &mut BitReader, out: &mut Vec<u8>, limit: usize) -> io::Result<()> {
        let mut lit_lengths = [0u8; 288];
        for (i, l) in lit_lengths.iter_mut().enumerate() {
            *l = match i {
                0..=143 => 8,
                144..=255 => 9,
                256..=279 => 7,
                _ => 8,
            };
        }
        let lit = Huffman::from_lengths(&lit_lengths);
        let dist_lengths = [5u8; 30];
        let dist = Huffman::from_lengths(&dist_lengths);
        inflate_block(br, out, &lit, &dist, limit)
    }

    fn inflate_dynamic(br: &mut BitReader, out: &mut Vec<u8>, limit: usize) -> io::Result<()> {
        const ORDER: [usize; 19] = [
            16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
        ];

        let hlit = br.bits(5)? as usize + 257;
        let hdist = br.bits(5)? as usize + 1;
        let hclen = br.bits(4)? as usize + 4;

        let mut code_lengths = [0u8; 19];
        for &idx in ORDER.iter().take(hclen) {
            code_lengths[idx] = br.bits(3)? as u8;
        }
        let code_huff = Huffman::from_lengths(&code_lengths);

        let total = hlit + hdist;
        let mut lengths = vec![0u8; total];
        let mut i = 0;
        while i < total {
            let sym = code_huff.decode(br)?;
            match sym {
                0..=15 => {
                    lengths[i] = sym as u8;
                    i += 1;
                }
                16 => {
                    if i == 0 {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "重复码出现在第一个符号",
                        ));
                    }
                    let prev = lengths[i - 1];
                    let repeat = br.bits(2)? as usize + 3;
                    for _ in 0..repeat {
                        if i >= total {
                            break;
                        }
                        lengths[i] = prev;
                        i += 1;
                    }
                }
                17 => {
                    let repeat = br.bits(3)? as usize + 3;
                    i += repeat.min(total - i);
                }
                18 => {
                    let repeat = br.bits(7)? as usize + 11;
                    i += repeat.min(total - i);
                }
                _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "码长符号越界")),
            }
        }

        let lit = Huffman::from_lengths(&lengths[..hlit]);
        let dist = Huffman::from_lengths(&lengths[hlit..]);
        inflate_block(br, out, &lit, &dist, limit)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// 用 stored 块构造一个最小可解压流：原样字节。
        fn stored_block(data: &[u8], is_final: bool) -> Vec<u8> {
            let mut v = Vec::new();
            // 位序：先 1 位 final，再 2 位类型(00)
            // 组合成一个字节的低 3 位
            let first = if is_final { 1u8 } else { 0 };
            v.push(first);
            let len = data.len() as u16;
            v.extend_from_slice(&len.to_le_bytes());
            v.extend_from_slice(&(!len).to_le_bytes());
            v.extend_from_slice(data);
            v
        }

        #[test]
        fn inflates_stored_block() {
            let payload = b"hello world";
            let stream = stored_block(payload, true);
            let out = inflate(&stream, payload.len()).unwrap();
            assert_eq!(out, payload);
        }

        #[test]
        fn inflates_two_stored_blocks() {
            let mut stream = stored_block(b"abc", false);
            stream.extend_from_slice(&stored_block(b"def", true));
            let out = inflate(&stream, 6).unwrap();
            assert_eq!(out, b"abcdef");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造一个 ZIP。每个条目是（名字，压缩方法，盘上字节，未压缩字节）。
    ///
    /// 偏移量、中央目录、EOCD 都是按真实布局算出来的 —— 以前那版只会写
    /// 单条目、偏移量恒为 0，于是「第二条的 local_header_offset 指错了」
    /// 这类问题一个都测不出来。
    fn build_zip(items: &[(&str, u16, Vec<u8>, &[u8])]) -> Vec<u8> {
        let mut z = Vec::new();
        let mut offsets = Vec::new();

        for (name, method, packed, raw) in items {
            offsets.push(z.len() as u32);
            let name_bytes = name.as_bytes();
            let crc = crc32(raw);
            z.extend_from_slice(b"PK\x03\x04");
            z.extend_from_slice(&20u16.to_le_bytes()); // version needed
            z.extend_from_slice(&0u16.to_le_bytes()); // flags
            z.extend_from_slice(&method.to_le_bytes());
            z.extend_from_slice(&0u16.to_le_bytes()); // time
            z.extend_from_slice(&0u16.to_le_bytes()); // date
            z.extend_from_slice(&crc.to_le_bytes());
            z.extend_from_slice(&(packed.len() as u32).to_le_bytes());
            z.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            z.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            z.extend_from_slice(&0u16.to_le_bytes()); // extra len
            z.extend_from_slice(name_bytes);
            z.extend_from_slice(packed);
        }

        let cd_start = z.len();
        for (i, (name, method, packed, raw)) in items.iter().enumerate() {
            let name_bytes = name.as_bytes();
            let crc = crc32(raw);
            z.extend_from_slice(b"PK\x01\x02");
            z.extend_from_slice(&20u16.to_le_bytes()); // version made by
            z.extend_from_slice(&20u16.to_le_bytes()); // version needed
            z.extend_from_slice(&0u16.to_le_bytes()); // flags
            z.extend_from_slice(&method.to_le_bytes());
            z.extend_from_slice(&0u16.to_le_bytes());
            z.extend_from_slice(&0u16.to_le_bytes());
            z.extend_from_slice(&crc.to_le_bytes());
            z.extend_from_slice(&(packed.len() as u32).to_le_bytes());
            z.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            z.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            z.extend_from_slice(&0u16.to_le_bytes()); // extra
            z.extend_from_slice(&0u16.to_le_bytes()); // comment
            z.extend_from_slice(&0u16.to_le_bytes()); // disk
            z.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
            z.extend_from_slice(&0u32.to_le_bytes()); // external attrs
            z.extend_from_slice(&offsets[i].to_le_bytes());
            z.extend_from_slice(name_bytes);
        }
        let cd_size = z.len() - cd_start;

        z.extend_from_slice(b"PK\x05\x06");
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&(items.len() as u16).to_le_bytes());
        z.extend_from_slice(&(items.len() as u16).to_le_bytes());
        z.extend_from_slice(&(cd_size as u32).to_le_bytes());
        z.extend_from_slice(&(cd_start as u32).to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z
    }

    /// 单个 stored 条目（大多数用例只需要这个）。
    fn make_stored_zip(name: &str, content: &[u8]) -> Vec<u8> {
        build_zip(&[(name, 0, content.to_vec(), content)])
    }

    /// 中央目录被截断：不许返回一份「看起来还行」的半截列表。
    #[test]
    fn a_truncated_central_directory_is_an_error() {
        let full = make_stored_zip("a.dll", b"payload");
        let parsed = parse_zip(&full).unwrap();
        assert_eq!(parsed.len(), 1);

        // 声称有 3 条，但目录里只有 1 条
        let mut broken = full.clone();
        let eocd_pos = broken.windows(4).position(|w| w == b"PK\x05\x06").unwrap();
        broken[eocd_pos + 10] = 3;
        broken[eocd_pos + 11] = 0;

        let err = parse_zip(&broken).unwrap_err();
        assert!(err.to_string().contains("提前结束"), "实际是：{}", err);
    }

    /// 内容被改过（CRC 对不上）：读的时候就要拒。
    #[test]
    fn a_wrong_crc_is_refused() {
        let tmp = crate::testutil::fresh_dir("aicraft_crc");
        let mut zip = make_stored_zip("lwjgl.dll", b"GOOD");
        // 把本地文件头里的内容改掉，CRC 留在原处
        let pos = zip.windows(4).position(|w| w == b"GOOD").unwrap();
        zip[pos..pos + 4].copy_from_slice(b"EVIL");
        let jar = tmp.join("n.jar");
        fs::write(&jar, &zip).unwrap();

        let entries = parse_zip(&zip).unwrap();
        let err = entries[0].read_data(&jar).unwrap_err();
        assert!(err.to_string().contains("内容校验失败"), "实际是：{}", err);
    }

    /// 条目声称的长度超过文件本身：不分配、直接报错。
    #[test]
    fn an_entry_longer_than_the_file_is_refused() {
        let tmp = crate::testutil::fresh_dir("aicraft_oversize");
        let zip = make_stored_zip("lwjgl.dll", b"abc");
        let jar = tmp.join("n.jar");
        fs::write(&jar, &zip).unwrap();

        let mut entries = parse_zip(&zip).unwrap();
        entries[0].compressed_size = 4 * 1024 * 1024 * 1024;
        let err = entries[0].read_data(&jar).unwrap_err();
        assert!(err.to_string().contains("超出文件本身"), "实际是：{}", err);
    }

    /// 声明「解开有 1 GB」的条目：按调用方的上限拒掉，不分配。
    #[test]
    fn an_entry_that_would_expand_past_the_cap_is_refused() {
        let tmp = crate::testutil::fresh_dir("aicraft_expand_cap");
        let zip = make_stored_zip("pack.mcmeta", b"payload");
        let jar = tmp.join("n.jar");
        fs::write(&jar, &zip).unwrap();

        let mut entries = parse_zip(&zip).unwrap();
        entries[0].uncompressed_size = 1024 * 1024 * 1024;
        let err = entries[0].read_data_within(&jar, 1024).unwrap_err();
        assert!(
            err.to_string().contains("超过这一条能读的"),
            "实际是：{}",
            err
        );
    }

    /// 压缩后很小、解开很大：调用方给多少额度就只能解到多少。
    #[test]
    fn inflate_within_stops_at_the_callers_cap() {
        let stream = stored_block_public(b"0123456789");
        // 头里没写长度（0），只能用调用方给的 4 字节
        let err = deflate::inflate_within(&stream, 0, 4).unwrap_err();
        assert!(err.to_string().contains("超过声明"), "实际是：{}", err);
    }

    /// 中央目录里写的扩展字段长度越界：整份目录作废，不是「就这一条算了」。
    #[test]
    fn an_extra_field_past_the_directory_end_is_an_error() {
        let mut zip = make_stored_zip("a.dll", b"payload");
        let cd_start = zip.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        // 中央目录条目里 extra_len 在 +30 处，改成一个大到离谱的值
        zip[cd_start + 30..cd_start + 32].copy_from_slice(&u16::MAX.to_le_bytes());
        let err = parse_zip(&zip).unwrap_err();
        assert!(
            err.to_string().contains("越过了目录末尾"),
            "实际是：{}",
            err
        );
    }

    /// 解压结果超过声明长度就停：没人能靠一个假头把内存顶穿。
    #[test]
    fn inflate_stops_at_the_declared_size() {
        let stream = stored_block_public(b"0123456789");
        // 声明只有 3 字节，实际要解出 10 字节
        let err = deflate::inflate(&stream, 3).unwrap_err();
        assert!(err.to_string().contains("超过声明"), "实际是：{}", err);
    }

    /// 同长度、不同内容：必须覆盖，不能只比大小就放过。
    #[test]
    fn same_size_different_bytes_get_overwritten() {
        let tmp = crate::testutil::fresh_dir("aicraft_same_size");
        let jar = tmp.join("n.jar");
        fs::write(&jar, make_stored_zip("lwjgl.dll", b"AAAA")).unwrap();
        let out_dir = tmp.join("out");

        let first = extract_natives(&[(jar.clone(), vec![])], &out_dir).unwrap();
        assert_eq!(first.extracted, 1);

        fs::write(&jar, make_stored_zip("lwjgl.dll", b"BBBB")).unwrap();
        let second = extract_natives(&[(jar, vec![])], &out_dir).unwrap();
        assert_eq!(second.overwritten, 1, "同长度的新内容该被写下去");
        assert_eq!(fs::read(out_dir.join("lwjgl.dll")).unwrap(), b"BBBB");
    }

    /// 同长度、同内容：不重复写盘。
    #[test]
    fn identical_content_is_not_rewritten() {
        let tmp = crate::testutil::fresh_dir("aicraft_same_bytes");
        let jar = tmp.join("n.jar");
        fs::write(&jar, make_stored_zip("lwjgl.dll", b"AAAA")).unwrap();
        let out_dir = tmp.join("out");

        extract_natives(&[(jar.clone(), vec![])], &out_dir).unwrap();
        let again = extract_natives(&[(jar, vec![])], &out_dir).unwrap();
        assert_eq!(again.extracted, 0);
        assert_eq!(again.overwritten, 0);
    }

    /// 造一个 stored 块的 deflate 流（测试里复用）。
    fn stored_block_public(data: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        v.push(1u8);
        let len = data.len() as u16;
        v.extend_from_slice(&len.to_le_bytes());
        v.extend_from_slice(&(!len).to_le_bytes());
        v.extend_from_slice(data);
        v
    }
    #[test]
    fn parses_zip_central_directory() {
        let zip = make_stored_zip("dir/foo.dll", b"dll-bytes");
        let entries = parse_zip(&zip).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "dir/foo.dll");
        assert_eq!(entries[0].uncompressed_size, 9);
    }

    // ---- DEFLATE 的两个哈夫曼分支 ----
    //
    // 向量由 Python 的 zlib 生成（`zlib.compressobj(9, zlib.DEFLATED, -15)`），
    // 不是手搓的位流 —— 手搓的只能证明「我写的和我想的一样」，
    // 真实的 jar 里跑的是 zlib 那一套。

    /// 固定哈夫曼块：`hello hello hello hello hello`（29 字节）。
    pub(super) const FIXED_BLOCK: &[u8] = &[
        0xCB, 0x48, 0xCD, 0xC9, 0xC9, 0x57, 0xC8, 0xC0, 0x4E, 0x02, 0x00,
    ];

    /// 动态哈夫曼块：`abcdefgh` 重复 5000 次（40000 字节）。
    pub(super) const DYNAMIC_BLOCK: &[u8] = &[
        0xED, 0xC5, 0x41, 0x01, 0x00, 0x40, 0x04, 0x00, 0xB0, 0xAC, 0x1C, 0x4E, 0xFF, 0x04, 0x8A,
        0x6C, 0x9F, 0x45, 0xBE, 0xEA, 0xF9, 0x1B, 0xB6, 0x6D, 0xDB, 0xB6, 0x6D, 0xDB, 0xB6, 0x6D,
        0xDB, 0xB6, 0x6D, 0xDB, 0xB6, 0x6D, 0xDB, 0xB6, 0x6D, 0xDB, 0xB6, 0x6D, 0xDB, 0xB6, 0x6D,
        0xDB, 0xB6, 0x6D, 0xDB, 0xB6, 0x6D, 0xDB, 0xB6, 0x6D, 0xDB, 0xB6, 0x6D, 0xDB, 0xB6, 0x6D,
        0xDB, 0xB6, 0x6D, 0xDB, 0xB6, 0x6D, 0xDB, 0xB6, 0x6D, 0xDB, 0xB6, 0x6D, 0xDB, 0xB6, 0x6D,
        0xDB, 0xB6, 0x6D, 0xDB, 0xB6, 0xF7, 0x00,
    ];

    /// 固定哈夫曼块里的重叠回溯：`a` 重复 1000 次（1000 字节）。
    pub(super) const RUN_BLOCK: &[u8] = &[
        0x4B, 0x4C, 0x1C, 0x05, 0xA3, 0x60, 0x14, 0x0C, 0x77, 0x00, 0x00,
    ];

    /// 动态哈夫曼块里的长距离重叠回溯：`xy` 重复 40000 次（80000 字节）。
    pub(super) const DYNAMIC_RUN_BLOCK: &[u8] = &[
        0xED, 0xC2, 0x01, 0x09, 0x00, 0x00, 0x00, 0x02, 0xA0, 0xDB, 0xF5, 0xBE, 0x01, 0x5D, 0x10,
        0x4D, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x67,
    ];

    #[test]
    fn inflates_a_fixed_huffman_block() {
        let out = deflate::inflate(FIXED_BLOCK, 29).unwrap();
        assert_eq!(out, b"hello hello hello hello hello");
    }

    /// 解出来的长度**恰好**等于声明值。
    ///
    /// 从前这里写的是 `len() >= 40000` 加一个前缀检查，注释还解释说
    /// 「最后那个匹配可以越过声明长度」—— 那是猜的。拿 zlib 解这四个
    /// 向量，长度分别是 29 / 40000 / 1000 / 80000，一个字节都不多。
    /// 松断言会放过「多吐了几百字节垃圾」这种真错，而它正是这条测试
    /// 该盯住的东西。
    #[test]
    fn inflates_a_dynamic_huffman_block() {
        let out = deflate::inflate(DYNAMIC_BLOCK, 40000).unwrap();
        assert_eq!(out, b"abcdefgh".repeat(5000));
    }

    #[test]
    fn a_match_that_overlaps_itself_repeats_the_byte() {
        let out = deflate::inflate(RUN_BLOCK, 1000).unwrap();
        assert_eq!(out, vec![b'a'; 1000]);
    }

    /// 一次回溯跨过 32 KB 窗口边界：距离码要能取到足够远的那一段。
    ///
    /// 整份逐字节比对，而不是只看前 80000 字节、也不放过多出来的尾巴。
    #[test]
    fn a_dynamic_block_can_reach_back_across_a_window() {
        let out = deflate::inflate(DYNAMIC_RUN_BLOCK, 80000).unwrap();
        assert_eq!(out, b"xy".repeat(40000));
    }

    /// 上限检查在哈夫曼分支里也要生效：解到一半就得停。
    #[test]
    fn a_huffman_block_stops_at_the_cap() {
        let err = deflate::inflate_within(DYNAMIC_BLOCK, 40000, 100).unwrap_err();
        assert!(err.to_string().contains("超过声明"), "实际是：{}", err);
        let err = deflate::inflate_within(RUN_BLOCK, 1000, 10).unwrap_err();
        assert!(err.to_string().contains("超过声明"), "实际是：{}", err);
    }

    /// 把合法流的每个前缀都喂进去：只能是 Err，不能 panic、不能越界读。
    #[test]
    fn every_prefix_of_a_valid_stream_is_an_error_not_a_panic() {
        for stream in [FIXED_BLOCK, DYNAMIC_BLOCK, RUN_BLOCK, DYNAMIC_RUN_BLOCK] {
            for cut in 0..stream.len() {
                let _ = deflate::inflate(&stream[..cut], 0);
            }
        }
    }

    /// 声明解压后是 0（流式写入的包会这样）时，退回调用方的额度，
    /// 而不是「一个字节都不许有」或者「随便解多少」。
    #[test]
    fn a_stream_that_declares_no_size_still_stops_at_the_cap() {
        let err = deflate::inflate_within(DYNAMIC_BLOCK, 0, 1000).unwrap_err();
        assert!(err.to_string().contains("超过声明"), "实际是：{}", err);
        // 额度够大时解得出完整的一份 —— 不多不少。
        let out = deflate::inflate_within(DYNAMIC_BLOCK, 0, 50000).unwrap();
        assert_eq!(out.len(), 40000);
    }

    // ---- EOCD 的识别 ----

    /// 注释里写了 `PK\x05\x06`：不能把它当成结尾标记。
    #[test]
    fn a_signature_inside_the_comment_is_not_the_end_record() {
        let mut zip = make_stored_zip("a.dll", b"payload");
        // 把原来的注释长度改成一段内容里含签名的注释
        let eocd = zip.windows(4).position(|w| w == b"PK\x05\x06").unwrap();
        let comment = b"see PK\x05\x06 in the docs";
        zip[eocd + 20..eocd + 22].copy_from_slice(&(comment.len() as u16).to_le_bytes());
        zip.extend_from_slice(comment);

        let entries = parse_zip(&zip).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "a.dll");
    }

    /// 尾部塞了另一个 zip：内层那个 EOCD 不能被误认成外层的。
    #[test]
    fn a_nested_zip_at_the_tail_does_not_steal_the_end_record() {
        // 外层只有一个条目，内容是完整的内层 zip —— 内层的 EOCD 就在外层
        // 数据中间，扫签名时它会先被看到。
        let payload = make_stored_zip("inner.txt", b"inner");
        let outer = build_zip(&[("outer.dll", 0, payload.clone(), &payload)]);

        let entries = parse_zip(&outer).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "outer.dll");
    }

    /// ZIP64：条目数写成 0xFFFF 时要说清楚「不支持」，而不是报一句
    /// 玩家看不懂的「提前结束」。
    #[test]
    fn a_zip64_package_says_so() {
        let mut zip = make_stored_zip("a.dll", b"payload");
        let eocd = zip.windows(4).position(|w| w == b"PK\x05\x06").unwrap();
        zip[eocd + 10..eocd + 12].copy_from_slice(&u16::MAX.to_le_bytes());
        let err = parse_zip(&zip).unwrap_err();
        assert!(err.to_string().contains("ZIP64"), "实际是：{}", err);
    }

    // ---- 压平目录与路径 ----

    /// 两个 jar 带同名不同内容的库：后写的赢，但要留下记录。
    #[test]
    fn a_collision_between_two_jars_is_written_down() {
        let tmp = crate::testutil::fresh_dir("aicraft_collide");
        let a = tmp.join("a.jar");
        let b = tmp.join("b.jar");
        fs::write(&a, make_stored_zip("lwjgl.dll", b"AAAA")).unwrap();
        fs::write(&b, make_stored_zip("lwjgl.dll", b"BBBB")).unwrap();

        let out = tmp.join("out");
        let report = extract_natives(&[(a, vec![]), (b, vec![])], &out).unwrap();
        assert_eq!(report.extracted, 2);
        assert_eq!(report.overwritten, 1);
        assert_eq!(fs::read(out.join("lwjgl.dll")).unwrap(), b"BBBB");

        let said = crate::logging::entries(None)
            .into_iter()
            .any(|e| e.message.contains("两个 jar 各带了一次"));
        assert!(said, "同名文件被覆盖时应当留一行日志");
    }

    /// 路径穿越：只取文件名，绝不能写到目标目录外面去。
    #[test]
    fn a_traversing_name_is_flattened_into_the_target() {
        let tmp = crate::testutil::fresh_dir("aicraft_traverse");
        let jar = tmp.join("n.jar");
        let zip = build_zip(&[
            ("../../evil.dll", 0, b"one".to_vec(), b"one"),
            ("..\\evil2.dll", 0, b"two".to_vec(), b"two"),
            ("C:\\x.dll", 0, b"three".to_vec(), b"three"),
        ]);
        fs::write(&jar, &zip).unwrap();

        let out = tmp.join("out");
        extract_natives(&[(jar, vec![])], &out).unwrap();
        for name in ["evil.dll", "evil2.dll", "x.dll"] {
            assert!(out.join(name).is_file(), "{} 应当落在目标目录里", name);
        }
        assert!(!tmp.join("evil.dll").exists(), "不能写到目标目录外面");
    }

    /// 多条目：第二条的 local_header_offset 必须指对，不能都当 0。
    #[test]
    fn the_second_entry_is_read_from_its_own_offset() {
        let tmp = crate::testutil::fresh_dir("aicraft_multi");
        let jar = tmp.join("n.jar");
        let zip = build_zip(&[
            ("one.dll", 0, b"111".to_vec(), b"111"),
            ("two.dll", 0, b"2222".to_vec(), b"2222"),
        ]);
        fs::write(&jar, &zip).unwrap();

        let entries = parse_zip(&zip).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[1].read_data(&jar).unwrap(), b"2222");
        assert_eq!(entries[0].read_data(&jar).unwrap(), b"111");
    }

    #[test]
    fn filters_native_payloads() {
        assert!(is_native_payload("org/lwjgl/lwjgl.dll"));
        assert!(is_native_payload("libfoo.so"));
        assert!(is_native_payload("libfoo.dylib"));
        assert!(!is_native_payload("META-INF/MANIFEST.MF"));
        assert!(!is_native_payload("meta-inf/LICENSE"));
        assert!(!is_native_payload("readme.txt"));
    }

    #[test]
    fn extracts_natives_to_directory() {
        let tmp = crate::testutil::fresh_dir("aicraft_test_natives");
        let _ = fs::remove_dir_all(&tmp);
        let zip = make_stored_zip("lwjgl.dll", b"FAKE-DLL-DATA");
        let jar = tmp.join("test-natives.jar");
        fs::create_dir_all(&tmp).unwrap();
        fs::write(&jar, &zip).unwrap();

        let out_dir = tmp.join("out");
        let report = extract_natives(&[(jar.clone(), vec![])], &out_dir).unwrap();
        assert_eq!(report.extracted, 1);
        let extracted = out_dir.join("lwjgl.dll");
        assert!(extracted.is_file());
        assert_eq!(fs::read(&extracted).unwrap(), b"FAKE-DLL-DATA");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn respects_exclude_prefixes() {
        let tmp = crate::testutil::fresh_dir("aicraft_test_natives_ex");
        let _ = fs::remove_dir_all(&tmp);
        let zip = make_stored_zip("META-INF/x.dll", b"should-skip");
        let jar = tmp.join("n.jar");
        fs::create_dir_all(&tmp).unwrap();
        fs::write(&jar, &zip).unwrap();

        let out_dir = tmp.join("out");
        // is_native_payload 已经过滤 META-INF，这里验证不会写出
        let report = extract_natives(&[(jar, vec!["META-INF/".into()])], &out_dir).unwrap();
        assert_eq!(report.extracted, 0);
        assert!(!out_dir.join("x.dll").exists());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn detects_present_natives() {
        let tmp = crate::testutil::fresh_dir("aicraft_test_present");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        assert!(!natives_present(&tmp));
        fs::write(tmp.join("a.dll"), b"x").unwrap();
        assert!(natives_present(&tmp));
        let _ = fs::remove_dir_all(&tmp);
    }
}
