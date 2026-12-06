//! 测试辅助：创建可用的临时目录，并在离开作用域时自动删掉。
//!
//! 直接用 `std::env::temp_dir().join("固定名字")` 在受限环境里会踩两个坑：
//!
//! 1. **并发冲突**：cargo 默认并行跑测试，多个用例抢同一个目录会互相删文件。
//! 2. **权限**：某些沙箱对 `%TEMP%` 下的固定路径有写入限制，表现为
//!    `create_dir_all` 返回 `PermissionDenied`，看起来像代码 bug，实则环境使然。
//!
//! 所以改用「每次唯一 + 允许回退到当前目录」的方式。
//!
//! 另外，回退到当前目录时目录就落在仓库里了 —— 以前靠每个用例手写
//! `testutil::cleanup(&tmp)` 收拾，只要有人忘了写（实际上忘了一大半），
//! 仓库根目录下就会不断堆 `aicraft-test-*`。现在 `fresh_dir` 返回的
//! [`TempDir`] 在 Drop 时会自己删，写不写 `cleanup` 都不会漏。

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// 起一个只服务这一份正文的回环 HTTP 服务，返回它的地址。
///
/// 下载那条路现在只认 https 与回环 http（`transport::proto_args`），
/// `file://` 会被 curl 直接掐掉 —— 测试想验证「下到哪儿、叫什么名字」，
/// 就得给一个它肯走的地址。这里用真的 HTTP 而不是 mock：要验的正是
/// curl 走完整条链路之后落盘的那一步。
///
/// 只接有限几次连接：下载可能因为重试再来一次，但不会来几十次；
/// 无限 `accept` 的线程在测试二进制里会一直挂着。
pub fn serve_bytes(body: Vec<u8>) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for _ in 0..8 {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            // 先把请求读掉再回话：Windows 的回环栈里，接收缓冲还压着没读走的
            // 数据就关连接，发出去的是 RST 而不是 FIN，curl 那边报「连接被重置」。
            let mut request = [0u8; 4096];
            let _ = stream.read(&mut request);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        }
    });
    format!("http://{}/file.bin", addr)
}

/// 拼一个只装 stored 记录的最小 ZIP（本地头 + 中央目录 + EOCD）。
///
/// 造测试用的“模组 jar”就靠它：真正的 jar 有几十 MB，而这里要验证的只是
/// 「清单能不能读出来」，两三份条目的 stored ZIP 就够了。
///
/// 放在 testutil 里而不是各 crate 的测试模块：`aicraft-ui` 的测试也要造 jar，
/// 两边各抄一份迟早会走形。
pub fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut z = Vec::new();
    let mut offsets = Vec::new();
    for (name, content) in entries {
        offsets.push(z.len() as u32);
        let name = name.as_bytes();
        z.extend_from_slice(b"PK\x03\x04");
        z.extend_from_slice(&20u16.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&[0u8; 4]);
        z.extend_from_slice(&crate::natives::crc32(content).to_le_bytes());
        z.extend_from_slice(&(content.len() as u32).to_le_bytes());
        z.extend_from_slice(&(content.len() as u32).to_le_bytes());
        z.extend_from_slice(&(name.len() as u16).to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(name);
        z.extend_from_slice(content);
    }
    let cd_start = z.len() as u32;
    for ((name, content), offset) in entries.iter().zip(&offsets) {
        let name = name.as_bytes();
        z.extend_from_slice(b"PK\x01\x02");
        z.extend_from_slice(&20u16.to_le_bytes());
        z.extend_from_slice(&20u16.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&[0u8; 4]);
        z.extend_from_slice(&crate::natives::crc32(content).to_le_bytes());
        z.extend_from_slice(&(content.len() as u32).to_le_bytes());
        z.extend_from_slice(&(content.len() as u32).to_le_bytes());
        z.extend_from_slice(&(name.len() as u16).to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z.extend_from_slice(&0u32.to_le_bytes());
        z.extend_from_slice(&offset.to_le_bytes());
        z.extend_from_slice(name);
    }
    let cd_size = z.len() as u32 - cd_start;
    z.extend_from_slice(b"PK\x05\x06");
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    z.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    z.extend_from_slice(&cd_size.to_le_bytes());
    z.extend_from_slice(&cd_start.to_le_bytes());
    z.extend_from_slice(&0u16.to_le_bytes());
    z
}

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// 一个临时目录，Drop 时递归删除。
///
/// 通过 `Deref<Target = Path>` 和 `AsRef<Path>` 提供 `&Path` 接口，
/// 所以既能 `dir.join("x")`，也能直接传给收 `&Path` 的函数。
pub struct TempDir {
    path: PathBuf,
}

impl Deref for TempDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// 创建一个全新的空临时目录；离开作用域时自动删除。
///
/// 优先 `%TEMP%`，失败则退回当前工作目录——后者通常是可写的。
pub fn fresh_dir(tag: &str) -> TempDir {
    let unique = format!(
        "aicraft-test-{}-{}-{}",
        tag,
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    );

    for base in [
        std::env::temp_dir(),
        std::env::current_dir().unwrap_or_default(),
    ] {
        let dir = base.join(&unique);
        if std::fs::create_dir_all(&dir).is_ok() {
            return TempDir { path: dir };
        }
    }

    // 两处都失败时仍然返回一个路径，让调用方自己报错。
    TempDir {
        path: std::env::temp_dir().join(&unique),
    }
}

/// 提前清理（Drop 时还会再试一次，重复调用无害）。
pub fn cleanup(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_dir_removes_itself_on_drop() {
        let path;
        {
            let dir = fresh_dir("selfclean");
            path = dir.to_path_buf();
            std::fs::write(dir.join("x.txt"), b"x").expect("应能写入");
            assert!(path.is_dir());
        }
        assert!(!path.exists(), "离开作用域后目录该被删掉");
    }

    #[test]
    fn temp_dir_behaves_like_a_path() {
        let dir = fresh_dir("aspath");
        std::fs::write(dir.join("a.txt"), b"a").expect("应能写入");
        // &TempDir 能直接当 &Path 传给函数
        assert!(dir.join("a.txt").is_file());
        cleanup(&dir);
        assert!(!Path::new(&*dir).exists());
    }
}
