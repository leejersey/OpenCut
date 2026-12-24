//! 启动外部程序的统一入口：各处都用 [`command`]，不要直接用 `Command::new`。

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

/// 创建子进程命令。Windows 上图形界面程序启动命令行工具会弹出黑色窗口，这里统一隐藏
pub fn command(program: impl AsRef<OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// 可执行文件在本平台的文件名（按优先级）。Windows 上没有扩展名的同名文件是给 Unix shell 用的脚本，不能运行
fn executable_names(name: &str) -> Vec<String> {
    if cfg!(windows) {
        ["exe", "cmd", "bat"].iter().map(|ext| format!("{name}.{ext}")).collect()
    } else {
        vec![name.to_string()]
    }
}

/// 在给定目录里按顺序查找可执行文件
pub fn find_executable(name: &str, dirs: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    let names = executable_names(name);
    dirs.into_iter().flat_map(|dir| names.iter().map(move |n| dir.join(n)).collect::<Vec<_>>()).find(|p| p.is_file())
}

/// `PATH` 里的目录
pub fn path_dirs() -> Vec<PathBuf> {
    std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default()
}

/// 启动用户安装的命令行工具（Codex 等）。
/// npm 在 Windows 上装的是 `.cmd` 启动脚本，经它转交的参数不能换行、也有长度限制，所以直接运行它指向的程序
pub fn cli_command(bin: &Path) -> Command {
    let is_script = bin.extension().is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
    let target = is_script.then(|| std::fs::read_to_string(bin).ok()).flatten().and_then(|s| shim_target(&s));
    let (Some(target), Some(dir)) = (target, bin.parent()) else {
        return command(bin);
    };
    let target = dir.join(target);
    if target.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) {
        return command(target);
    }
    let node = find_executable("node", std::iter::once(dir.to_path_buf()).chain(path_dirs()));
    let mut cmd = command(node.unwrap_or_else(|| PathBuf::from("node")));
    cmd.arg(target);
    cmd
}

/// npm / pnpm 生成的 `.cmd` 启动脚本真正运行的文件（相对脚本所在目录）
fn shim_target(script: &str) -> Option<String> {
    script
        .split('"')
        .filter_map(|s| s.strip_prefix(r"%dp0%\").or_else(|| s.strip_prefix(r"%~dp0\")))
        .filter(|s| {
            let lower = s.to_ascii_lowercase();
            !lower.ends_with("node.exe") && [".js", ".cjs", ".mjs", ".exe"].iter().any(|e| lower.ends_with(e))
        })
        .next_back()
        .map(str::to_string)
}

/// 结束进程及它启动的子进程
pub fn terminate(pid: u32) {
    let pid = pid.to_string();
    let _ = if cfg!(windows) {
        command("taskkill").args(["/PID", &pid, "/T", "/F"]).output()
    } else {
        command("kill").args(["-TERM", &pid]).output()
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn npm_shim_points_to_the_real_script() {
        let npm = "@ECHO off\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n) ELSE (\r\n  SET \"_prog=node\"\r\n)\r\n\
                   endLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\"  \"%dp0%\\node_modules\\@openai\\codex\\bin\\codex.js\" %*\r\n";
        assert_eq!(shim_target(npm).as_deref(), Some(r"node_modules\@openai\codex\bin\codex.js"));
        let pnpm = "@IF EXIST \"%~dp0\\node.exe\" (\r\n  \"%~dp0\\node.exe\"  \"%~dp0\\global\\5\\codex.js\" %*\r\n)";
        assert_eq!(shim_target(pnpm).as_deref(), Some(r"global\5\codex.js"));
        assert_eq!(shim_target("@echo off\r\n\"C:\\tools\\agy.exe\" %*"), None);
    }

    #[test]
    fn executables_are_found_by_platform_name() {
        let dir = std::env::temp_dir().join(format!("oc_exe_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["tool", "tool.cmd"] {
            std::fs::write(dir.join(f), "").unwrap();
        }
        let expect = if cfg!(windows) { "tool.cmd" } else { "tool" };
        assert_eq!(find_executable("tool", [dir.clone()]), Some(dir.join(expect)));
        assert_eq!(find_executable("missing", [dir.clone()]), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
