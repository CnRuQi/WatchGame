# WatchGame

WatchGame 是一款使用纯 Rust (`x86_64-pc-windows-gnu`) 构建的轻量级 Windows 游戏硬件与帧率监控工具，旨在替代 GamePPLite，消除句柄泄漏、全局定时器污染与闭源驱动依赖。

## 相对 GamePPLite 的关键改进

- **零内核句柄泄漏**：业务结构体严禁保存裸 `HANDLE`，所有内核对象统一由 `OwnedWinHandle`（内部封装 `std::os::windows::io::OwnedHandle`）、`JobObjectGuard`、`SingleInstanceGuard` 及 `RegKeyGuard` 托管；按需进程扫描采用 `K32EnumProcesses` 枚举 PID，并仅在用户停留在「进程监控」页时临时创建一个即用即关的 Toolhelp 快照补齐线程数，实测 50 轮采样 `delta = 0`。
- **零全局定时器污染**：全工程禁用 `timeBeginPeriod(1)`，采样调度统一使用 `CreateWaitableTimerExW(CREATE_WAITABLE_TIMER_HIGH_RESOLUTION)` 与手动重置 Win32 `Event`（`CancelSignal`）。
- **纯原生多线程架构**：`std::thread` + `crossbeam-channel` + `arc-swap`，无 `tokio` / `skia-safe` / `ferrisetw` / `egui_plot`。
- **内核事件驱动会话生命周期**：通过 `WaitForMultipleObjects` 直接监听游戏进程句柄，实测强杀进程 ~110–170ms 内即可感知 `process_exited` 并原子落库，无需高频轮询。
- **精确游戏识别与虚拟显卡过滤**：默认精确 exe 白名单 + 显式黑名单（自排除 `WatchGame.exe`、`GamePPLite.exe`、`scrshot.exe`、`DeepSeek Harness.exe`、`electron.exe` 等），关闭易误判的启发式全屏识别，并自动识别过滤 `GameViewer` / `MuMu` / `Zako` / `Parsec` / `Microsoft Basic` 虚拟显示适配器。
- **非管理员优雅降级 & 原子配置**：无管理员权限时 ETW 自动降级为 `AccessDeniedNeedsAdmin`、磁盘温度等受限传感器安全返回 `None`；配置原子写入，控制接口采用单行 NDJSON 命名管道 `\\.\pipe\WatchGame_IPC_v1`。

## 界面与体验（v1.0.0-beta）

- **MIUIX (HyperOS) 双色主题**：支持「跟随系统」「云白浅色」「曜石深色」三态切换（左侧栏底部快捷循环或设置页分段选择器），DWM 标题栏颜色即时同步，自绘曲线与柱状图完整适配浅/深双色。
- **窗口居中与分辨率/DPI 自适应**：自动探测活动显示器工作区与 DPI，高分屏舒展显示，紧凑屏（如 1080p@150%、1366×768）自动缩放并支持垂直滚动，首帧物理精确居中。
- **内嵌 GitHub 自动更新中心**：「系统自检与设置 → 软件更新与关于」支持三通道检测（网页重定向 / `version.json` CDN / GitHub REST API，遵守 SemVer 2.0 预发布全序比较）、代理模式（跟随系统 / 自定义 / 直连）、Beta 通道开关、流式下载进度与取消、SHA-256 与 Zip Slip 校验，以及一键覆盖升级并重启（保留便携版 `data\` 与 `portable.flag`）。

## 安装版与便携版区别

| 对比项 | 安装版 (`WatchGame-Setup-v<ver>-windows-x64.exe`) | 便携版 (`WatchGame-v<ver>-windows-x64.zip`) |
| --- | --- | --- |
| 分发方式 | Inno Setup 6 中文现代向导 | 解压即用（根目录含 `WatchGame.exe` 与 `portable.flag`） |
| `portable.flag` | 不包含 | 包含 |
| 数据目录 | `%LOCALAPPDATA%\WatchGame`（Low IL 下自动回退 `LocalLow`） | 程序目录 `data\`（要求目录可写） |
| 快捷方式/自启 | 向导可选勾选桌面快捷方式与开机自启 | 手动创建或使用设置页开机自启 |
| 在线自动更新 | 自动检测写入权限，必要时 UAC 提权覆盖 | 原地更新并保留 `data\` 与 `portable.flag` |
| 卸载行为 | 清理 Run 自启项并询问是否移除本地数据 | 直接删除解压目录即可 |

## 6 个 Workspace Crate 职责

| Crate | 职责 |
| --- | --- |
| `wg-core` | 共享强类型数据模型、`APP_VERSION`/`GITHUB_REPO`、便携模式探测、`OwnedWinHandle`/定时器/取消事件/Job/单实例原语、TOML 原子配置、IPC NDJSON 协议、滚动文件日志 |
| `wg-sensors` | 多频率分层调度器、混合架构 CPU（P/E 核拆分）、GPU（NVML-first + NVAPI/DXGI 回退与虚拟屏过滤）、内存、磁盘（低频温度）、网络（RAII `FreeMibTable`）、按需 Top-N 进程扫描与自身句柄诊断 |
| `wg-fps` | 独立 ETW 实时帧率采集引擎（DXGI/D3D9/DxgKrnl/DwmCore 去重）、1% / 0.1% Low 滚动与直方图统计、`SessionManager` 进程句柄等待监听 |
| `wg-storage` | 单写线程 `rusqlite`（bundled WAL）4 表持久化、100 条/5s 批量事务、崩溃孤儿恢复、原子 CSV/JSON 导出 |
| `wg-overlay` | Direct2D + DirectWrite 分层无焦点透明按需懒加载 HUD 浮窗、4 套预设、9 宫格锚点、拖动解锁、防录屏、全局热键、`WinEventHook` 与被动 `WM_INPUT` 鼠标时间戳 |
| `wg-app` | `WatchGame.exe` 入口、守护进程、Named Pipe IPC 服务端、GitHub 三通道自动更新器、`tray-icon` 托盘、`JobObjectGuard` 托管按需 `eframe 0.31 (glow)` MIUIX 双色控制台（5 标签页）、窗口居中自适应、开机自启与 4 项 `--selftest` |

## 安装与从源码打包

- **安装版用户**：运行 `WatchGame-Setup-v1.0.0-beta-windows-x64.exe`，按中文向导提示选择目录及是否创建桌面快捷方式/开机自启。若从本地带 Low-IL ACL 标签的 `dist\` 目录直接运行安装包被拒，请先复制到桌面或下载目录再执行（从 GitHub Releases 下载的安装包无此问题）。
- **便携版用户**：解压 `WatchGame-v1.0.0-beta-windows-x64.zip` 至常规可写目录（如 `D:\Tools\WatchGame\`），双击 `WatchGame.exe` 即可运行。
- **从源码构建双包与发布资产**（自动使用外部 `%TEMP%\wg-target-release` 作为 `CARGO_TARGET_DIR`，规避工作区 Low IL ACL 问题）：

```powershell
# 1. 构建 release 并生成安装版 + 双暂存目录（dist\watchgame-install 与 dist\watchgame-portable）
python scripts/package_installer.py

# 2. 生成便携 zip、SHA256SUMS.txt 与 version.json
python scripts/package_release.py --notes-file path\to\notes.md

# 3. 上传 GitHub Release（预发布加 --prerelease）
python scripts/upload_release.py --notes-file path\to\notes.md --prerelease
```

> **重要提示（Low Mandatory Level 目录）**：如果工程目录或解压目录继承了 `Mandatory Label\Low Mandatory Level:(OI)(CI)(NW)` ACL 标签，直接从该目录启动 `WatchGame.exe` 时程序会自动切换为单进程前台模式（无系统托盘）并给出提示；如需后台托盘常驻与完整体验，请安装或复制到 `%LOCALAPPDATA%\WatchGame\` 或其他常规中完整性目录。

## 运行模式与提权

- `WatchGame.exe`：启动后台守护进程并打开主面板（重复启动会通过 IPC 唤醒已有实例）。
- `WatchGame.exe --minimized`：仅在系统托盘后台待机启动（开机自启使用该参数）。
- `WatchGame.exe --ui --daemon-pid <pid>`：由守护进程按需拉起并通过 `JobObjectGuard` 托管，关窗即释放 UI/OpenGL 内存。
- **启用 ETW 实时 FPS**：非管理员下仅监控硬件与会话；在托盘菜单或控制台顶部点击 **「以管理员身份重启」**（UAC 提权）即可启用实时 DXGI/D3D9/DxgKrnl 帧率统计。

## 自动化自检 (`--selftest`)

`WatchGame.exe` release 版采用 `windows_subsystem = "windows"`，在 PowerShell 5.1 中建议使用 `Start-Process -Wait -PassThru -RedirectStandardOutput` 捕获退出码与输出：

```powershell
$exe = "$env:LOCALAPPDATA\WatchGame\WatchGame.exe"
$out = "$env:TEMP\wg_selftest.txt"

# 1. 实时硬件传感器 JSON 与合理性断言（CPU P/E 核、非虚拟去重 GPU、RAM/Disk/Net）
Start-Process -FilePath $exe -ArgumentList "--selftest sensors" -Wait -PassThru -RedirectStandardOutput $out

# 2. 连续 N 轮传感器 + Top-30 进程扫描句柄净增检测（断言 delta <= 5）
Start-Process -FilePath $exe -ArgumentList "--selftest handles --iterations 50" -Wait -PassThru -RedirectStandardOutput $out

# 3. 真实子进程强杀检测延迟与落库校验（断言 detect_ms < 1000 且 end_reason = process_exited）
Start-Process -FilePath $exe -ArgumentList "--selftest session-kill" -Wait -PassThru -RedirectStandardOutput $out

# 4. 10,000 样本 WAL 批量写入、孤儿恢复及 CSV/JSON 真实字节数导出校验
Start-Process -FilePath $exe -ArgumentList "--selftest storage" -Wait -PassThru -RedirectStandardOutput $out
```
