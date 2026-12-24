/** Windows 版界面文字：源码统一写 macOS 的按键符号和系统名称，打包 Windows 版时整体换成对应说法 */
const WINDOWS_TEXT: Array<[RegExp, string]> = [
  [/⇧⌘/g, "Ctrl+Shift+"],
  [/⌘(?=\S)/g, "Ctrl+"],
  [/⌘/g, "Ctrl"],
  [/⇧(?=\S)/g, "Shift+"],
  [/⇧/g, "Shift"],
  [/⌥/g, "Alt"],
  [/⌫/g, "Backspace"],
  [/访达|Finder/g, "资源管理器"],
  [/(macOS )?钥匙串/g, "Windows 凭据管理器"],
];

export function toWindowsText(code: string): string {
  return WINDOWS_TEXT.reduce((out, [from, to]) => out.replace(from, to), code);
}

/** Tauri 打包时会给出目标平台；单独运行前端时按本机判断 */
export function targetsWindows(env = process.env, platform: string = process.platform): boolean {
  return (env.TAURI_ENV_PLATFORM ?? (platform === "win32" ? "windows" : platform)) === "windows";
}
