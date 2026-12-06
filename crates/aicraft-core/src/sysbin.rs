//! 系统自带的小工具，按**绝对路径**启动。
//!
//! 启动器一路都在起子进程：`curl.exe` 下载、`reg.exe` 读注册表、
//! `powershell.exe` 开文件选择框、`clip.exe` 写剪贴板……从前这些地方一律写成
//! `spawn::silent("reg.exe")` 这样的**裸名字**，交给 Windows 自己去搜。
//!
//! 但 Windows 的搜索顺序里，**驱动器的当前目录**和**启动器自己的工作目录**
//! 都排在 `System32` 前面：谁往那儿放一个同名 `reg.exe`，下一次自检就替我们
//! 跑起来了。启动器的目录是玩家能写的（整合包、日志都往那儿落），这条路径并不
//! 需要管理员权限。
//!
//! 所以这里统一算出绝对路径。顺带修掉另一个老问题：从前 `curl_path()` 写死
//! `C:\Windows\System32\curl.exe`，Windows 装在别的盘上就找不到，只能退回
//! PATH —— 又把手动改成了自动。现在从 `%SystemRoot%` 推。

use std::path::PathBuf;

/// Windows 目录：优先信 `%SystemRoot%`，取不到才退回 `C:\Windows`。
///
/// 不做「路径存不存在」的探测：取不到就是取不到，返回一个绝对路径，
/// 让 `spawn` 那边报一句「起不来」，比悄悄退回裸名字好。
pub fn windows_dir() -> PathBuf {
    match std::env::var_os("SystemRoot") {
        Some(root) if !root.is_empty() => PathBuf::from(root),
        _ => PathBuf::from(r"C:\Windows"),
    }
}

/// `System32` 目录。
pub fn system32() -> PathBuf {
    windows_dir().join("System32")
}

/// `%SystemRoot%\<name>.exe` —— `explorer.exe` 住在这里，**不在** System32。
pub fn windows_exe(name: &str) -> PathBuf {
    if cfg!(windows) {
        windows_dir().join(format!("{}.exe", name))
    } else {
        PathBuf::from(name)
    }
}

/// `System32\<name>.exe`。
pub fn system32_exe(name: &str) -> PathBuf {
    if cfg!(windows) {
        system32().join(format!("{}.exe", name))
    } else {
        PathBuf::from(name)
    }
}

/// `powershell.exe`：系统自带的 Windows PowerShell 5.1 在 `System32` 的
/// 子目录里，不在 System32 本身。
pub fn powershell() -> PathBuf {
    if cfg!(windows) {
        system32()
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe")
    } else {
        PathBuf::from("powershell")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_is_an_absolute_path() {
        // 裸名字就是劫持面：进程搜索顺序里当前目录排在 System32 前面。
        if !cfg!(windows) {
            return;
        }
        assert!(windows_dir().is_absolute());
        assert!(system32_exe("reg").is_absolute());
        assert!(system32_exe("curl").is_absolute());
        assert!(windows_exe("explorer").is_absolute());
        assert!(powershell().is_absolute());
    }

    #[test]
    fn the_paths_point_where_windows_actually_puts_them() {
        if !cfg!(windows) {
            return;
        }
        assert_eq!(system32_exe("reg"), system32().join("reg.exe"));
        assert_eq!(windows_exe("explorer"), windows_dir().join("explorer.exe"));
        assert_eq!(
            powershell(),
            system32().join("WindowsPowerShell").join("v1.0").join("powershell.exe")
        );
        // 这台机器上这几个文件确实在，说明推算方式对得上真实布局。
        assert!(system32_exe("reg").is_file(), "System32 里应当有 reg.exe");
        assert!(windows_exe("explorer").is_file(), "Windows 目录里应当有 explorer.exe");
        assert!(powershell().is_file(), "应当有 Windows PowerShell 5.1");
    }

    #[test]
    fn the_windows_directory_follows_the_system_root() {
        if !cfg!(windows) {
            return;
        }
        // 写死 C:\Windows 的版本在装在 D 盘的机器上会一路退回 PATH。
        let root = std::env::var_os("SystemRoot");
        if let Some(root) = root {
            assert_eq!(windows_dir(), PathBuf::from(root));
        }
    }
}