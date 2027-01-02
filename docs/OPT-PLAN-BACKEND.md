# WatchGame 后端性能优化与全信息准确显示技术规格（OPT-PLAN-BACKEND）

> 生成时间：2027-01-02（本机实测：Windows 11 专业工作站版 10.0.28000 / Build 28000，非管理员 Shell，`D:\Program Files\WatchGame\WatchGame.exe` 13,165,056 B，2026-12-31 构建；NVIDIA GeForce RTX 3060 Laptop GPU 驱动 32.0.16.2140；3 块物理 SSD：`WD_BLACK SN770 1TB` / `Predator SSD GM7000 1TB` / `X12 SSD 256GB`）。
>
> 约束说明：本文件为只读诊断产出，未修改任何源码、配置、NTFS ACL 或用户进程；隔离测试使用 `WATCHGAME_INSTANCE_SUFFIX=_audit`，测后已优雅退出且确认零残留进程。

---

## 0. 执行摘要与 Top 5 关键结论

| 优先级 | 关键结论 | 实测/源码证据 | 预期收益 |
|---|---|---|---|
| **P0** | **空闲单核 CPU 均值 1.307% 超出 <1% 目标，根因在 `TrayIdle` 仍高频跑 PDH 通配查询、NVAPI、1s 进程全扫与 `HighResTimer`** | 实测 PID 8752（2s..22s）均值 `1.307%`（峰值 `3.850%`）；`cpu.rs:1609`、`gpu.rs:1337`、`daemon.rs:1577/1665/1825/1863` | 空闲单核 CPU 降至 `<0.3%` |
| **P0** | **启发式误判 3 个桌面程序（`Weixin.exe`/`rustyfiles.exe`/`argus-admin.exe`）为游戏，且存在旧 `config.toml` 黑名单漂移** | `watchgame.db` 6 条会话全为误判（含 0s/2s 噪点）；用户 `config.toml` 仅保留 10 条旧黑名单（缺失 `WeChat.exe`/`Weixin.exe`）；`session.rs:46/49/58/647` 门槛过宽 | 彻底消除日常软件误触发与 <3s 垃圾记录 |
| **P0** | **磁盘 I/O 在空闲态全为 0.00 MB/s / 0.0%，非管理员 PDH `\PhysicalDisk(*)` 实测可用且无需 `diskperf -Y`** | 实测 `SNAP_T6_IO` 全盘 0；PDH `\PhysicalDisk(0 c: d:)` 实测写 `298.6 KB/s`、`0.67%` 活跃 | 跨硬件/权限稳定获取磁盘读写速率与繁忙度 |
| **P1** | **`nvml.dll`（24.9 MB）与 `nvapi64.dll`（6.15 MB）在 `TrayIdle` 常驻；Win11 Build 28000 非管理员 `K32EmptyWorkingSet` 实测有效且零句柄波动** | 模块快照：`nvml.dll` 23,996+1,524 KB、`nvapi64` 5,752+548 KB；实测 `K32EmptyWorkingSet` `ok=1, err=0`，WS `37.02→0.89 MB`（-97.6%），句柄 `177→177` | 深度空闲 WS 可压至 `<10 MB`，释放 >6 MB（可选 31 MB）映射 |
| **P1** | **`include_prerelease=true` 必触发 2 条 404 WARN 噪声；`ControlTraceW(EVENT_TRACE_CONTROL_UPDATE)` 已在 `windows-0.58.0` 导出** | 日志实证 tier1/tier2 404 WARN（`updater.rs:821-847`）；`Diagnostics::Etw::EVENT_TRACE_CONTROL_UPDATE = 2` 可直接调用 | 消除更新检查假告警；ETW 空闲刷新中断降 `50×` |

---

## 1. 本机空闲占用基线实测（`WATCHGAME_INSTANCE_SUFFIX=_audit`）

### 1.1 测试条件
- 二进制：`D:\Program Files\WatchGame\WatchGame.exe --minimized`（非管理员 Medium IL，启动 PID `8752`）
- 隔离后缀：`$env:WATCHGAME_INSTANCE_SUFFIX = '_audit'`（命名管道 `\\.\pipe\WatchGame_IPC_v1_audit`，ETW 会话 `WatchGame_ETW_Session_audit`）
- 注：`WATCHGAME_INSTANCE_SUFFIX` **未隔离** `config.toml` 与 `watchgame.db`（由 `AppConfig::default_data_dir()` 决定）；测试前已只读确认 `watchgame.db` 孤儿会话数为 `0`，测试期间未触发任何游戏会话，未修改用户数据。
- 采样窗口：`t=2s` 初始化后每 2s 采样 1 次，共 10 次（`t=4s..22s`），总计 `20s`。

### 1.2 20s 资源轨迹

| 时间(s) | Private(MB) | Working Set(MB) | 句柄数 | 区间单核 CPU% | 累计均值单核 CPU% |
|---:|---:|---:|---:|---:|---:|
| 2（基线） | 37.41 | 54.34 | 266 | — | —（累计 `0.4688s`） |
| 4 | 37.41 | 54.48 | 264 | 3.850 | 3.850 |
| 6 | 37.49 | 54.76 | 264 | 0.000 | 1.916 |
| 8 | 37.49 | 54.92 | 264 | 0.707 | 1.492 |
| 10 | 37.49 | 54.92 | 264 | 1.559 | 1.508 |
| 12 | 37.49 | 54.92 | 264 | 2.337 | 1.669 |
| 14 | 37.49 | 54.92 | 264 | 2.339 | 1.778 |
| 16 | 37.49 | 54.92 | 264 | 0.000 | 1.529 |
| 18 | 37.46 | 54.62 | 264 | 0.779 | 1.437 |
| 20 | 37.48 | 54.75 | 264 | 0.775 | 1.364 |
| 22（结束） | 37.49 | 54.76 | 264 | 0.780 | **1.307** |

- 汇总：Private **`37.41–37.49 MB`**（<60 MB 达标），Working Set **`54.34–54.92 MB`**，句柄 **`266→264`**（Δ=`-2`；内部自诊断 `t=6s: 266/266 (Δ=0)`，`t=18s: 265/264 (Δ=+1)`），总 CPU 时间 `0.7344s`（`t=2s..22s` 增量 `0.2656s`），**单核平均 CPU `1.307%`**（超出 `<1%` 预算，周期性尖峰出现在 4s/12s/14s，与 `TrayIdle` 下 5s 周期 `CpuCollector`+`GpuCollector` 采样吻合）。
- 退出验证：`{"type":"shutdown"}` 返回 `{"type":"ack"}`，`EXITED_CLEANLY=True`，**`REMAINING_WATCHGAME_COUNT=0`**。

### 1.3 快照内容（`t=6s` IPC `get_snapshot`）
- `power_mode = TrayIdle`，`etw_status = "AccessDeniedNeedsAdmin"`，`pawnio_status = "NeedsAdmin"`
- CPU：`temp_c = 58.05°C (ACPI Thermal Zone (PDH))`，`power_w = 35.59W (PDH EMI)`
- GPU：`NVIDIA GeForce RTX 3060 Laptop GPU`，`backend = NVML`，`usage = 4.0%`，`temp = 48.0°C`，`hotspot = 51.72°C`，`fan_pct = None`，`fan_rpm = None`，`power = 27.06W`，`clk = 1425/7001 MHz`（`t=18s`：`gpu_temp = 48.0°C`，`hotspot = 51.91°C`，`cpu_temp = 58.05°C`）
- 网络：`net_cnt = 1`
- 磁盘（**异常点**）：5 个逻辑盘全部 `r=0.00, w=0.00, act=0.0%`（温度 `C:/D: 34.0°C`，`G: 53.0°C`，`M:/P: None`）

### 1.4 进程已加载关键 DLL 与静态 PE 导入核查
进程共加载 `60` 个模块，大体积关键模块如下：

| 模块 | 大小(KB) | 加载方式 | 说明 |
|---|---:|---|---|
| `nvml.dll`（DriverStore `nvaci.inf`） | 23,996 | 动态 `libloading` | 最大单一 DLL 映射（含 `System32\nvml.dll` 1,524 KB，合计 ~**24.9 MB**） |
| `d2d1.dll` | 6,356 | **静态 PE 导入** | 虽 `OverlayRenderer::new()` 懒初始化（`controller.rs:498`），但单二进制链接期已映射 |
| `nvapi64_impl.dll`（DriverStore） | 5,752 | 动态 `libloading` | 首次 `GpuCollector::sample()` 即加载（含 `nvapi64.dll` 548 KB，合计 ~**6.15 MB**） |
| `dwrite.dll` | 2,464 | **静态 PE 导入** | 同上（单二进制链接期映射） |
| `winhttp.dll` | 1,192 | **静态 PE 导入** | `ureq`/`WinHttpGetIEProxyConfigForCurrentUser` 依赖 |
| `OPENGL32.dll` | 1,096 | **静态 PE 导入** | `eframe`/`glutin` 依赖 |
| `pdh.dll` / `powrprof.dll` | 332 / 380 | 动态 `libloading` | `CpuCollector::new()` 立即加载 |
| `dxgi.dll` / `d3d11.dll` | **未加载** | 动态 `libloading` | NVML-first 快路径成功避免 D3D/DXGI 初始化 |

> 架构备注：仅通过 `FreeLibrary` 无法卸载静态导入的 `d2d1.dll`/`dwrite.dll`/`OPENGL32.dll`（合计 ~9.7 MB）。若后续追求极端常驻内存，需评估延迟加载（`/DELAYLOAD`）或拆分为极轻 daemon 与 UI/overlay 子进程；现阶段优先通过释放动态 DLL（`nvapi64`、可选 `nvml`）与 `K32EmptyWorkingSet` 取得立竿见影的收益。

---

## 2. PDH 磁盘与非 NVIDIA GPU 计数器实机探测

### 2.1 磁盘计数器：`\PhysicalDisk(*)`

#### 实测输出（非管理员 `Get-Counter`，间隔 1s 连续 2 帧）
`Get-Counter -ListSet 'PhysicalDisk'` 确认英文计数器可用：`\PhysicalDisk(*)\% Disk Time`、`\PhysicalDisk(*)\Disk Read Bytes/sec`、`\PhysicalDisk(*)\Disk Write Bytes/sec`、`\PhysicalDisk(*)\% Idle Time`。

| 采样时刻 | InstanceName | Disk Read Bytes/sec | Disk Write Bytes/sec | % Disk Time |
|---|---|---:|---:|---:|
| Sample 1 (22:44:58) | `0 c: d:` | 0 | 2,558.99 | 0.0757 |
| Sample 1 (22:44:58) | `1 g:` | 0 | 0 | 0 |
| Sample 1 (22:44:58) | `2 m: p:` | 0 | 0 | 0 |
| Sample 1 (22:44:58) | `_total` | 0 | 2,558.99 | 0.0252 |
| Sample 2 (22:44:59) | `0 c: d:` | 0 | **298,636.45**（0.285 MB/s） | **0.6678** |
| Sample 2 (22:44:59) | `1 g:` | 0 | 0 | 0 |
| Sample 2 (22:44:59) | `2 m: p:` | 0 | 0 | 0 |
| Sample 2 (22:44:59) | `_total` | 0 | 298,636.45 | 0.2226 |

#### 本机物理盘与盘符精确映射（`Win32_DiskDrive` + `Get-Partition`）

| DiskNumber | Model | Interface | 总容量(GB) | 分区盘符(容量) | PDH 实例名 |
|---:|---|---|---:|---|---|
| 0 | `NVMe WD_BLACK SN770 1TB` | SCSI | 931.5 | `C:` (300 GB)、`D:` (631.2 GB) | `0 c: d:` |
| 1 | `NVMe Predator SSD GM7000 1TB` | SCSI | 953.9 | `G:` (953.9 GB) | `1 g:` |
| 2 | `X12 SSD 256GB` | SCSI | 238.5 | `M:` (99.9 GB)、`P:` (138.6 GB) | `2 m: p:` |

#### 对照现有 `crates/wg-sensors/src/disk.rs` 根因
1. **为何 `SNAP_T6_IO` 全盘 0.00**：
   - 实测本机 `diskperf` 输出“automatically enabled on demand”，且非管理员调用 `IOCTL_DISK_PERFORMANCE` **全部成功**（`Drive0..2` 均 `ok=1, ret=88`，`Drive0` 1.5s 增量 `d_bw=190,976 B, d_wt=69,803, d_it=14,989,090`）。
   - `disk.rs` 显示 0 的直接原因是：**首次采样**时 `prev_io.sampled_at` 为 `None`（`disk.rs:176`），只能算出 0；随后 `daemon` 切换至 `TrayIdle`，而 `DiskCollector::min_interval(TrayIdle)` 返回 `None`（`disk.rs:640`），再未发生第二次采样。
2. **为何仍须引入 PDH `\PhysicalDisk(*)` 方案（主路径或可靠回退）**：
   - 许多未激活 `diskperf -Y` 或使用特殊 NVMe/RAID/虚拟驱动的机器上，`IOCTL_DISK_PERFORMANCE` 会返回失败并被 `disk.rs:212-222` 永久置为 `perf_supported = false`；PDH Perflib 由 Windows 按需自动启用且无需管理员。
   - `disk.rs:184-196` 计算 `d_rw = d_read_time + d_write_time`、`d_rw / (d_rw + d_idle)` 在并发读写重叠时会失真，而 PDH `% Disk Time`（或 `100.0 - % Idle Time`，推荐夹紧到 `0.0..=100.0`）与任务管理器口径一致。
   - `disk.rs` 当前常驻最多 8 个 `\\.\PhysicalDriveN` 句柄，深度空闲时也不释放。

#### 精确解析与映射算法规格
- 使用独立的 `PdhDiskSensors`（复用 `cpu.rs` 同款 `OwnedPdhQuery` + `PdhAddEnglishCounterW` 英文路径，避免中文系统本地化失败，且便于 `disable_drive_scan = true` 时单独释放，不重建 CPU PDH 查询）。
- 订阅计数器：
  - `\PhysicalDisk(*)\Disk Read Bytes/sec`
  - `\PhysicalDisk(*)\Disk Write Bytes/sec`
  - `\PhysicalDisk(*)\% Disk Time`（或同时取 `\% Idle Time` 做 `100 - idle` 上限保护，防止队列深度 >1 时 `% Disk Time > 100`；最终均 `.clamp(0.0, 100.0)`）
- 实例名解析 `parse_physical_disk_instance(name: &str) -> Option<PhysicalDiskKey>`：
  1. `trim()` 后若 `eq_ignore_ascii_case("_Total")` 直接跳过。
  2. 先按首个空白（`split_whitespace()`）切分首段 token：若能解析为 `u32`（如 `"0"`、`"1"`、`"2"`），映射为 `disk_index: u32`。
  3. 同时解析后续所有满足 `len()==2 && bytes[0].is_ascii_alphabetic() && bytes[1]==b':'` 的盘符（统一转大写 `char`），作为 `letters: Vec<char>` 兜底映射。
- 关联到 `DiskMetrics`：
  1. 优先用 `self.volume_to_disk.get(&letter)`（来自 `IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS`，`disk.rs:462-498`）匹配 `disk_index`。
  2. 若无 `disk_index`（如某些存储池/无 extents 卷），回退按 `letters.contains(&letter)` 匹配。
  3. 单位换算：`read_mb_s = (raw_bytes_per_sec / (1024.0 * 1024.0)).max(0.0) as f32`，`write_mb_s` 同理；`active_pct = raw_pct.clamp(0.0, 100.0) as f32`。
  4. **同一物理盘上的多个卷（如 `C:`/`D:` 同属盘 `0`，`M:`/`P:` 同属盘 `2`）共享该物理盘的吞吐与繁忙度**；`DiskMetrics.name` 维持 `"{letter}: ({model_name})"`（与 `disk.rs:367` 现有口径兼容，UI 层如需物理盘聚合可按相同 `model_name` 去重汇总）。
  5. **首帧预热**：与 `cpu.rs:333-347` 相同，打开后立即 `collect()` 一次打基线，至少间隔 `50ms` 后再读取速率值。
- **`disable_drive_scan = true` 同步跳过**：
  - `DiskCollector::apply_sensor_config`：置 `self.pdh_disk = None`（立即 `PdhCloseQuery` 释放句柄与缓冲），同时释放全部 `PhysicalDriveAccess::Open` 句柄并清空 `volume_to_disk`。
  - `DiskCollector::sample` 与 `min_interval` 与 `refresh` 均保持提前返回（不打开、不枚举、不 `collect`）。

---

### 2.2 非 NVIDIA GPU 计数器：`\GPU Engine(*)\Utilization Percentage`

#### 实测输出（非管理员 `Get-Counter`）
- 总实例数：**`420`**。
- 样例路径格式：
  - `\\crq\gpu engine(pid_10536_luid_0x00000000_0x00013166_phys_0_eng_0_engtype_3d)\utilization percentage`
  - `\\crq\gpu engine(pid_10536_luid_0x00000000_0x00013166_phys_0_eng_13_engtype_security_1)\utilization percentage`（注意 `security_1` 含下划线！）
- 本机 distinct `engtype`：`3d` (69)、`copy` (162)、`legacyoverlay` (27)、`videodecode` (27)、`security` (27)、`videoencode` (27)、`vr` (27)（另有 `security_1` 尾部带编号）。
- 本机 LUID 与 DXGI 适配器实测对照：

| DXGI 序号 | 适配器名称 | VendorId | Flags | 显存(MB) | LUID | PDH 实例数 | PDH `3d` 汇总 |
|---:|---|---:|---:|---:|---|---:|---:|
| 0 | `NVIDIA GeForce RTX 3060 Laptop GPU` | `0x10DE` | `0x0` | 5994 | `0x00000000_0x00013166` | 378 | **2.321%**（27 实例） |
| 1..3 | RTX 3060 IDD 克隆（GameViewer/MuMu/Zako） | `0x10DE` | `0x0` | 5994 | `0x0002803d`/`0x00023df2`/`0x000238e5` | 0 | — |
| 4 | `Microsoft Basic Render Driver` (WARP) | `0x1414` | `0x2` | 0 | `0x00000000_0x00016ed1` | 42 | 0.000%（42 实例） |

- 实测非零 3D 进程 Top 3：`pid_28568 = 1.374%`、`pid_12280 = 0.544%`（**正好是 `rustyfiles.exe`**！）、`pid_1460 = 0.399%`；`copy` 汇总 `0.347%`（其中 `pid_4 = 0.303%`）。

#### 解析与聚合算法规格（AMD/Intel 回退路径）
- 仅在 `used_nvml_fast_path == false` 且存在非虚拟适配器 `usage_pct == 0.0`（主要是 `GpuVendor::Amd | GpuVendor::Intel | GpuVendor::Other`）时懒创建 `PdhGpuEngineCollector`，避免 NVIDIA 快路径承担 420 实例的额外开销。
- 实例名解析 `parse_gpu_engine_instance(name: &str) -> Option<(i64, String)>`（全小写匹配）：
  1. 提取 `_engtype_`：用 `name.rsplit_once("_engtype_")` 获取后缀 `engtype`（**避免**用 `[^_]+` 正则截断 `security_1`、`video_decode` 等含下划线类型）。
  2. 提取 `_luid_0x<HIGH>_0x<LOW>_`：从 `name.find("_luid_0x")` 起切片两个 16 进制数（`high: u32`, `low: u32`），按与 `gpu.rs:248` 完全一致的方式组合 `luid = ((high as i32 as i64) << 32) | (low as i64)`（注：`low` 为 `u32`，转换 `i64` 不做符号扩展，匹配 `DXGI_ADAPTER_DESC1.AdapterLuid`）。
- 聚合逻辑（对齐 Windows 任务管理器语义）：
  1. 对同一 `luid` 按 `engtype` 分组求和：`totals: HashMap<(i64, String), f64>`（忽略 `pid` 维度跨进程累加）。
  2. 单卡总占用率 = 该 `luid` 下各引擎总和的最大值（典型包括 `3d`、`copy`、`compute`、`videodecode`、`videoencode`），并 `.clamp(0.0, 100.0)`；优先仅对 `gpu.luid == Some(luid)` 回填，若 `gpu.luid` 为 `None` 不盲配。
  3. 对 `engtype` 做大小写无关匹配，确保 `3d` / `3D` 均命中；缓存复用 `array_buf: Vec<u64>`（420 实例约 32–64 KB，低于 `PDH_ARRAY_MAX_U64_LEN` 上限）。
  4. **首帧预热**：`\GPU Engine(*)\Utilization Percentage` 同样需要连续 2 次 `PdhCollectQueryData`（间隔 `>=50ms`）才能输出真实速率值；在 `PdhGpuEngineCollector` 首次调用时完成基线采集并在次帧填充 `usage_pct`，防止 AMD/Intel 永久返回 `0%`。

---

## 3. NVIDIA 懒加载 + 深度 `TrayIdle` 休眠 + `K32EmptyWorkingSet` 可行性

### 3.1 `wg-sensors` 各采集源 `new()` 与 `TrayIdle` 行为盘点

| 采集源（文件:行号） | `new()` 阶段加载/打开 | `min_interval(TrayIdle)` | `TrayIdle` 实际唤醒周期 | 仍返回 `Some(...)`？ | 句柄/内存问题 |
|---|---|---|---|---|---|
| `CpuCollector` (`cpu.rs:1165, 1608`) | 立即加载 `ntdll.dll`/`powrprof.dll`/`pdh.dll` 并创建含 5 个通配计数器的 PDH 查询（含 ACPI 温度）；`PawnCpuReader` 在首次 `sample()` 尝试（`cpu.rs:1320`） | **`Some(Duration::ZERO)`** | **每 5s** | **是** | **主要空闲 CPU 来源**：每 5s 跑 5 个 PDH 通配查询 + `NtQuerySystemInformation(8)` + `CallNtPowerInformation(11)` |
| `GpuCollector` (`gpu.rs:1185, 1334`) | **立即调用** `NvmlProvider::try_load()`（映射 ~24.9 MB）；`nvapi64.dll`（~6.15 MB）延至首次 `sample()`（`gpu.rs:1299`） | **`Some(Duration::from_secs(5))`** | **每 5s** | **是** | 空闲仍常驻 `nvml.dll` + `nvapi64.dll`（共 ~31.1 MB 映射），且每 5s 调 NVML+NVAPI |
| `MemoryCollector` (`memory.rs:60`) | 无句柄、无额外 DLL | **`Some(Duration::ZERO)`** | **每 5s** | **是** | 仅 `GlobalMemoryStatusEx`，开销可忽略 |
| `NetworkCollector` (`network.rs:219`) | 无常驻句柄（`GetIfTable2` 用后 `FreeMibTable`） | `None` | 暂停 | 否 | 正常 |
| `DiskCollector` (`disk.rs:640`) | 仅初始化状态数组；首次 `sample()` 打开最多 8 个 `PhysicalDriveN` 句柄 | `None`（`idle_sleep_enabled=true`） | 暂停 | 否 | 句柄在 `TrayIdle` **仍保持打开**（未置 `Unprobed`） |
| `SelfDiagnosticsCollector` (`diagnostics.rs:171`) | 无句柄（伪句柄 `GetCurrentProcess()`） | **`Some(Duration::from_secs(10))`** | **每 10s** | **是** | 低开销，但每 10s 触发 `ArcSwap::rcu` 快照深拷贝 |

注：`engine.rs:120-132` 定义 `base_fast_interval(TrayIdle)` = `(sample_interval * 5).max(5s)`。

### 3.2 `enter_deep_idle()` 设计（连续 `TrayIdle` 满 `30s` 触发）

#### 接口扩展（`wg-sensors/src/engine.rs`）
在 `MetricSource` trait（`engine.rs:24-44`）增加默认空实现：
```rust
fn enter_deep_idle(&mut self) {}
```
在 `run_scheduler_loop`（`engine.rs:501`）维护状态：
- `idle_entered_at: Option<Instant>`（切入 `TrayIdle` 时置 `Some(now)`，切出时置 `None`）
- `deep_idle_active: bool`（切出 `TrayIdle` 时清零并触发 `on_mode_change(mode)` 与 `next_due = None` 立即唤醒采集）
- `last_ws_trim_at: Option<Instant>`（`30s` 冷却）
- 当 `mode == PowerMode::TrayIdle && cfg.idle_sleep_enabled && !deep_idle_active && idle_entered_at.is_some_and(|t| now.duration_since(t) >= Duration::from_secs(30))`：
  1. 对所有 `MetricSource` 调用 `enter_deep_idle()`。
  2. 执行 `trim_working_set_with_cooldown(&mut last_ws_trim_at, Duration::from_secs(30))`。
  3. 置 `deep_idle_active = true`。

#### 各采集源 `enter_deep_idle()` 动作
1. **`GpuCollector`**：
   - **必做（P0）**：`self.nvapi.take(); self.nvapi_load_attempted = false;` —— 卸载 `nvapi64.dll` + `nvapi64_impl.dll`（释放 ~**6.15 MB** 映射，消除空闲热点查询）；唤醒后下次 `sample()` 自动懒加载，无需重启。
   - **可选进阶（P2，需实测加载延迟）**：同时评估释放 `self.nvml.take()`（释放 ~**24.9 MB** 映射，仅在 `deep_idle_active` 时卸掉，唤醒时 `try_load()` 懒重载并记录耗时；若 NVML 初始化耗时 >80ms 或导致驱动句柄抖动，则保留 `nvml` 仅暂停轮询）。
   - **注意**：`GpuCollector::new()` 中仍保留按需首次加载或改为 `nvml_load_attempted` 懒加载（首次 `sample()` 加载），这样 `--minimized` 且立刻进入深休眠的场景甚至无需映射 `nvml.dll`。
   - 同时建议将 `GpuCollector::min_interval(TrayIdle)` 在 `deep_idle_active` 期间暂停（保留最后一次快照值，或拉长至 `30s`），避免每 5s 又触发 `nvapi64` 重载！
2. **`CpuCollector`**：
   - `self.pawn.take();` —— 释放 PawnIO 设备句柄（`OwnedWinHandle`），重置 `last_energy_at = None`（`PawnCpuReader` 再次打开时会重采基线，不会产生功耗尖峰）；不修改 `pawn_backoff` 的 `NeedsAdmin`/`Unsupported` 状态，防止唤醒后反复重试被拒路径。
   - 深休眠期间拉长 `CpuCollector` 的轮询间隔至 `30s`（或跳过 PDH 通配 `collect`），将空闲单核 CPU 压入 `<0.3%`。
3. **`DiskCollector`**：
   - 将全部 `PhysicalDriveAccess::Open(_)` 复位为 `Unprobed`（关闭物理盘句柄，不妨碍 SATA/NVMe 低功耗休眠），清缓存 `volume_to_disk` 待唤醒重映射；不改动 `Denied` 冷却时间。
4. **`SelfDiagnosticsCollector`**：
   - 保持 `10s` 或拉长至 `30s`，记录一次 trim 后 Working Set 供观测。

### 3.3 `K32EmptyWorkingSet(GetCurrentProcess())` 实机验证与兼容性

#### Win11 Build 28000 非管理员实测结果
在隔离 Python 进程（Medium IL，分配并触碰 16 MB 页）中直接调用 `kernel32.K32EmptyWorkingSet(GetCurrentProcess())`：
```text
K32EmptyWorkingSet ok=1 err=0
  before: priv=27.38MB ws=37.02MB handles=177
  after : priv=27.38MB ws=0.89MB handles=177
  touch : priv=27.38MB ws=1.06MB handles=177
```
- **权限**：非管理员 **无权限错误**（`ok=1, err=0`）。
- **收益**：Working Set 从 `37.02 MB` 骤降至 `0.89 MB`（**-97.6%**）；Private Commit 不变（`27.38 MB`）。
- **句柄兼容性（`handle_delta == 0`）**：`GetCurrentProcess()` 为伪句柄，前后句柄数严格 **`177 → 177`（Δ=`0`）**，完全不破坏自诊断 `handle_delta`。
- **唤醒即时性**：仅需触发软缺页（从 Standby/Modified List 回收，无需重新读盘），首字节触碰即刻恢复至 `1.06 MB`，延迟 `<1–5ms`；仅限 `TrayIdle` 深休眠态 + `30s` 冷却执行（绝不在 `DesktopVisible`/`InGameOverlay` 调用，防止 UI/游戏抖动）。
- **依赖**：`wg-sensors/Cargo.toml` 已开启 `Win32_System_ProcessStatus`，无需新增 crate。
- **验收注意**：释放 `nvapi64`/`PawnCpuReader`/`PhysicalDriveN` 会让深休眠时句柄数**下降**，唤醒重新打开后恢复原值；`--selftest handles` 不进入 30s 深休眠，不受影响。

---

## 4. `ControlTraceW(EVENT_TRACE_CONTROL_UPDATE)` 动态调整 `FlushTimer` 可行性

### 4.1 API 与依赖核查
- `windows-0.58.0`（`D:\Dev-Tool\cargo\registry\src\...\Win32\System\Diagnostics\Etw\mod.rs:884`）**已原生导出**：
  - `EVENT_TRACE_CONTROL_QUERY = EVENT_TRACE_CONTROL(0u32)`
  - `EVENT_TRACE_CONTROL_STOP = EVENT_TRACE_CONTROL(1u32)`
  - `EVENT_TRACE_CONTROL_UPDATE = EVENT_TRACE_CONTROL(2u32)`
- 无需修改 `Cargo.toml`。
- 现存实现（`crates/wg-fps/src/etw.rs`）：
  - `ETW_LOG_FILE_MODE = EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_USE_MS_FLUSH_TIMER`（`etw.rs:48`，`0x0100 | 0x0010`）
  - `ETW_FLUSH_TIMER_MS = 10`（`etw.rs:51`）
  - `TracePropertiesBuffer`（`etw.rs:1164-1241`）
  - `query_etw_session_losses`（`etw.rs:1249-1273`）
  - `EtwFpsEngine`（`etw.rs:1596-1765`）

### 4.2 `EtwFpsEngine::set_idle_mode(idle: bool) -> bool` 精确规格
根据 Microsoft Learn `ControlTraceW` + `EVENT_TRACE_CONTROL_UPDATE` 规格与 Win11 Build 28000 行为：

1. **防重复调用**：在 `EtwFpsEngine` 新增 `idle_mode: AtomicBool`（初始 `false`，即活跃 `10ms`）；若 `self.idle_mode.load(Ordering::Acquire) == idle` 直接返回 `true`，仅在状态翻转时调用内核 API。
2. **先 `QUERY` 再 `UPDATE`（推荐安全模式）**：
   - 将 `TracePropertiesBuffer::new` 末尾预留字符串空间从 `+128` 扩至 `+1024`（或新增 `for_update(name)`），避免 `QUERY` 回写完整 `LoggerName` 时返回 `ERROR_BAD_LENGTH`。
   - 先调 `ControlTraceW(CONTROLTRACE_HANDLE { Value: handle }, PCWSTR::null(), props.as_mut_ptr(), EVENT_TRACE_CONTROL_QUERY)` 取回当前内核会话属性（确保 `Wnode.BufferSize`、`Wnode.Guid`、`LoggerNameOffset`、`BufferSize`、`MinimumBuffers`、`LogFileMode` 均与运行态一致）。
3. **`EVENT_TRACE_PROPERTIES` 关键字段设置**：
   - `Wnode.BufferSize`：保持总缓冲字节数。
   - `Wnode.Guid` / `LoggerNameOffset`：保留 `QUERY` 返回值；若直接新建 buffer 则必须填 `session_guid` 和 `LoggerNameOffset = size_of::<EVENT_TRACE_PROPERTIES>() as u32`。
   - `LogFileNameOffset`：明确置 **`0`**（纯实时会话无日志文件）。
   - `LogFileMode`：**必须保留** `EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_USE_MS_FLUSH_TIMER`（若丢掉 `0x0010`，`FlushTimer` 会被按**秒**解释，导致 `500` 变成 `500s`！若丢掉 `EVENT_TRACE_REAL_TIME_MODE`，会关闭实时消费！）。
   - `MaximumBuffers`：置 **`0`**（MSDN 规定 `UPDATE` 时传 `0` 表示保持不变），避免意外缩池导致丢帧。
   - `FlushTimer`：设为 `if idle { 500 } else { 10 }`（**必须非零**，MSDN 规定 `0` 表示不更新 `FlushTimer`）。
4. **调用与权限降级**：
   - `ControlTraceW(CONTROLTRACE_HANDLE { Value: handle }, PCWSTR::null(), props.as_mut_ptr(), EVENT_TRACE_CONTROL_UPDATE)`
   - 若 `session_control.active` 为 `None`（例如非管理员 `AccessDeniedNeedsAdmin`）、或已 `stopped`，立即返回 `false`（无操作）。
   - 若返回 `ERROR_ACCESS_DENIED (5)` 或 `ERROR_WMI_INSTANCE_NOT_FOUND (4201)`，记录 `debug!` 日志并返回 `false`；**绝不**将 `EtwStatus` 改为 `Failed`，也不做重试循环。
   - 成功后更新 `self.idle_mode.store(idle, Ordering::Release)`。
5. **收益与调用点**：
   - 活跃态（`InGameOverlay` / `DesktopVisible` 且需实时监测）：`10ms` 消除突发到达抖动。
   - 空闲态（`TrayIdle`）：`500ms` 将内核→消费线程 flush 唤醒从 `100 次/s` 降至 **`2 次/s`（-50×）**，同时保持白名单/启发式识别响应 `<=500ms`。
   - 单元测试：`TracePropertiesBuffer` 字段断言（`LogFileMode & 0x10 != 0`、`LogFileMode & REAL_TIME != 0`、`FlushTimer == 500/10`、`MaximumBuffers == 0`）；实机 `UPDATE` 测试标记 `#[ignore]` 供管理员终端执行。

---

## 5. 启发式误判根因与 `blacklist_exes` 精准扩充清单

### 5.1 实机误判证据（`watchgame-daemon.log.2026-12-31` + `watchgame.db`）

| 来源 | 会话 ID | 进程名 | 完整路径 | 时长(s) | 均帧(FPS) | DX | 结束原因 |
|---|---:|---|---|---:|---:|---|---|
| DB + 日志 | 5 | `Weixin.exe` | `D:\Program Files\Tencent\Weixin\Weixin.exe` | 21 | 22.95 | DXGI | `idle_timeout` |
| DB + 日志 | 6 | `Weixin.exe` | `D:\Program Files\Tencent\Weixin\Weixin.exe` | 37 | 7.27 | DXGI | `idle_timeout` |
| DB | 7 | `rustyfiles.exe` | `C:\Users\33468\AppData\Local\rustyfiles\current\rustyfiles.exe` | **0** | None | DXGI | `recovered_after_crash` |
| 日志 | 2 | `argus-admin.exe` | `C:\Program Files\Argus Privileged\...\argus-admin.exe` | 38 | 15.84 | — | `idle_timeout` |
| 日志 | 3 | `rustyfiles.exe` | `C:\Users\33468\AppData\Local\rustyfiles\current\rustyfiles.exe` | 15 | 94.79 | — | `idle_timeout` |
| DB + 日志 | 8 | `argus-admin.exe` | `C:\Program Files\Argus Privileged\runtime\dev.argus.taskmanager\...\argus-admin.exe` | 12 | 95.44 | Unknown | `idle_timeout` |
| DB + 日志 | 9 | `Weixin.exe` | `D:\Program Files\Tencent\Weixin\Weixin.exe` | 17 | 15.78 | DXGI | `idle_timeout` |
| DB | 10 | `rustyfiles.exe` | `C:\Users\33468\AppData\Local\rustyfiles\current\rustyfiles.exe` | **2** | 87.64 | DXGI | `recovered_after_crash` |

### 5.2 四重根因分析
1. **旧 `config.toml` 黑名单漂移（最易忽视的高危缺陷）**：
   - `C:\Users\33468\AppData\Local\WatchGame\config.toml` 中 `blacklist_exes` 仅含 **10 条**（`WatchGame.exe`, `GamePPLite.exe`, `scrshot.exe`, `DeepSeek Harness.exe`, `electron.exe`, `Code.exe`, `chrome.exe`, `msedge.exe`, `explorer.exe`, `dwm.exe`），而 `crates/wg-core/src/config.rs:364-447` 的默认列表有 80+ 条（含 `WeChat.exe` 等）。因缺乏 `blacklist_rev` 增量合并迁移，老用户升级后永远吃不到新增默认黑名单！
2. **默认黑名单缺项**：
   - 微信 4.x 将主进程从 `WeChat.exe` 改名为 **`Weixin.exe`**，而 `config.rs:413` 仅列了 `"WeChat.exe"`。
   - Rust/Tauri/WebView2 桌面工具（`rustyfiles.exe`、`argus-admin.exe`、`argus-service.exe`、`Antigravity.exe` 等）不在黑名单中；PDH 实测 `rustyfiles.exe`（PID 12280）确实在渲染 DXGI 3D 引擎（`0.544%`）。
3. **`has_strong_3d_evidence()`（`session.rs:647-657`）与覆盖率阈值（`session.rs:58`）过松**：
   - 现逻辑：`present_mode.is_hardware() || allows_tearing || exe_path.is_game_library_path() || monitor_coverage >= 0.90`。
   - Windows 11 下开启 MPO/DirectComposition 后，普通桌面应用（如微信视频、egui/Tauri/Chromium）即使未全屏也会上报 `HardwareIndependentFlip` / `HardwareComposedIndependentFlip`，直接满足 `present_mode.is_hardware()`！
   - 任何带标题栏（`WS_CAPTION`）的**最大化**普通窗口实测覆盖率可达 `0.97–1.00`（实测 `Antigravity` 最大化 `rect=(-8,-8,2568,1448)`、`style=0x15C70000`、`WS_CAPTION=True`、`IsZoomed=True`，面积占比 `100%`），轻松穿透 `HEURISTIC_COVERAGE_THRESHOLD = 0.90`！
4. **帧率/采样门槛过低 + 无最短持久化过滤**：
   - `HEURISTIC_MIN_FPS = 10.0`（`session.rs:46`）、`HEURISTIC_MIN_SAMPLES = 15`（`session.rs:49`），滚动动画 1.5s 即可达标；且 `daemon.rs:593-610` 在 `SessionEvent::Started` 瞬间即写入 SQLite，产生 `0s`（#7）与 `2s`（#10）垃圾行。

### 5.3 精确修复规格
1. **`blacklist_exes` 精准扩充清单（写入 `wg-core/src/config.rs` 默认列表）**：
   - **微信/国产通讯与办公**：`Weixin.exe`、`WeChatAppEx.exe`、`WXWork.exe`、`QQNT.exe`、`TIM.exe`、`DingTalk.exe`、`Feishu.exe`、`Lark.exe`、`wps.exe`、`wpp.exe`、`et.exe`
   - **文件/任务/系统管理工具（本机实锤）**：`rustyfiles.exe`、`argus-admin.exe`、`argus-service.exe`、`Everything.exe`、`Listary.exe`、`SystemInformer.exe`、`ProcessHacker.exe`、`procexp.exe`、`procexp64.exe`、`MiSmartShareHandoff.exe`、`MiSmartShareHost.exe`
   - **AI/IDE/开发工具**：`Antigravity.exe`、`Cursor.exe`、`Windsurf.exe`、`idea64.exe`、`clion64.exe`、`rider64.exe`、`pycharm64.exe`、`goland64.exe`、`webstorm64.exe`、`sublime_text.exe`、`zed.exe`、`Postman.exe`、`Obsidian.exe`、`Notion.exe`
   - **媒体/看图/辅助工具**：`PotPlayerMini.exe`、`Bilibili.exe`、`CloudMusic.exe`、`QQMusic.exe`、`Snipaste.exe`、`PixPin.exe`、`ShareX.exe`、`PowerToys.Settings.exe`、`PowerToys.Peek.UI.exe`
   - **迁移机制**：在 `GameDetectionConfig` 增加 `#[serde(default)] pub builtin_blacklist_rev: u32`（当前 `BUILTIN_BLACKLIST_REV = 1`）。`AppConfig::sanitize()` 检测到 `rev < 1` 时，按大小写无关**增量并集**合并默认 `blacklist_exes`（不删除用户已有条目），然后置 `rev = 1`，解决旧 `config.toml` 漂移问题。
2. **`WS_CAPTION` 最大化排除规则（`wg-fps/src/session.rs`）**：
   - 新增 helper：`pub fn is_maximized_captioned_window(hwnd: HWND) -> bool`：
     - 读 `style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32` 与 `is_zoomed = IsZoomed(hwnd).as_bool()`。
     - `const WS_CAPTION_MASK: u32 = 0x00C0_0000;`（`WS_BORDER | WS_DLGFRAME`，必须完整匹配 `(style & WS_CAPTION_MASK) == WS_CAPTION_MASK`）。
     - 返回 `is_zoomed && (style & WS_CAPTION_MASK) == WS_CAPTION_MASK`。
   - 对非白名单、非自定义路径、非游戏库路径（`!is_game_library_path`）的启发式候选窗口，若 `is_maximized_captioned_window(hwnd)` 为 `true`，直接判定为桌面软件窗口，排除（重置 pending）。
3. **收紧覆盖率与帧率/帧数门槛（`wg-fps/src/session.rs`）**：
   - `HEURISTIC_COVERAGE_THRESHOLD`: `0.90` → **`0.97`**（`session.rs:58`；无边框全屏游戏典型值为 `1.00`，`0.97` 容忍轻微 DPI 舍入同时排除带任务栏最大化窗口 `~0.967`）。
   - `HEURISTIC_MIN_FPS`: `10.0` → **`20.0`**（`session.rs:46`）。
   - `HEURISTIC_MIN_SAMPLES`: `15` → **`45`**（`session.rs:49`）。
   - `has_strong_3d_evidence` 增强：对于非游戏库路径的启发式窗口，要求 `(monitor_coverage >= 0.97 && !is_maximized_captioned)` **且** `(present_mode.is_hardware() || allows_tearing)`（不再让小窗口的 MPO/Flip 单独触发游戏会话；游戏库路径仍保持直接命中）。
4. **过滤 `<3s` 噪点会话（`wg-app/src/daemon.rs`）**：
   - 定义 `const MIN_PERSISTED_SESSION_SECS: u64 = 3;`。
   - **推荐方案（延迟落库）**：在 `SessionEvent::Started` 先不立即 `storage.start_session`（仅保存内存态待确认会话），直到 `elapsed_secs >= 3` 且有样本（或 `is_mock == true` / 用户强绑 `pinned`）才插入 SQLite；或者简化过渡方案：在 `SessionEvent::Ended`（`daemon.rs:640`）若 `!info.is_mock && duration_s < 3` 则跳过结束更新并调用 `storage.delete_session(db_id)`，防止DB出现 #7（0s）/#10（2s）类噪点行（延迟落库更优，可顺便避免崩溃后出现 `0s recovered_after_crash` 脏行）。

---

## 6. 补充检查精确规格

### 6.1 `wg-sensors/src/gpu.rs` 轻量 `nvapi64` 增加 `NvAPI_GPU_GetTachReading`
- **现状核查**：`NVAPI_ID_GPU_GET_TACH_READING = 0x5F60_8315`（`gpu.rs:36`）与 `get_tach` 函数指针（`gpu.rs:902-903`）**已经解析**，且已在 DXGI 回退路径 `impl GpuProvider::enrich()`（`gpu.rs:1109-1117`）中调用，只是 NVML 快路径 `enrich_hotspot_only()`（`gpu.rs:956-983`）未调用它。
- **本机实测返回值**（RTX 3060 Laptop GPU）：
  ```text
  NvAPI_Initialize: 0
  EnumPhysicalGPUs rc: 0 count: 1
  GPU[0] name=NVIDIA GeForce RTX 3060 Laptop GPU GetTachReading rc=-104 rpm=0
  NVAPI -104 = NVAPI_NOT_SUPPORTED
  nvidia-smi fan.speed = [N/A]
  ```
- **结论与规格**：笔记本 EC 控风不支持 VBIOS 转速计（返回 `-104 = NVAPI_NOT_SUPPORTED`），桌面独显通常支持。在 `NvapiDevice` 新增 `tach_supported: bool`（初始 `true`），在 `enrich_hotspot_only()` 中当 `gpu.fan_rpm.is_none() && dev.tach_supported` 时调用 `get_tach`：
  - 若 `rc == NVAPI_OK && (1..20_000).contains(&rpm)` → `gpu.fan_rpm = Some(rpm)`。
  - 若 `rc == -104`（`NVAPI_NOT_SUPPORTED`）→ 将 `dev.tach_supported = false`，后续轮询永久跳过零开销，且保持 `gpu.fan_rpm = None`（绝不伪造 `0 RPM`）。
  - 可将方法名保持兼容并在注释中标明“hotspot + optional tach”。

### 6.2 `wg-app/src/updater.rs` 在 `include_prerelease == true` 时的 404 WARN 噪声
- **日志实证**（`watchgame-daemon.log.2026-12-31` 第 51–52 行）：
  ```text
  WARN WatchGame::daemon::updater: updater tier 1 failed error=未能从重定向 URL 解析版本标签: https://github.com/CnRuQi/WatchGame/releases
  WARN WatchGame::daemon::updater: updater tier 2 failed error=CDN version.json 不可达: https://github.com/CnRuQi/WatchGame/releases/latest/download/version.json?ts=1798697056: status code 404
  ```
- **根因行号**：
  - `updater.rs:821-847`：`check_for_updates()` 即使在 `cfg.include_prerelease == true`（且仓库仅存在 prerelease `v1.0.0-beta`、无 stable latest）时，仍无条件先调用 `check_tier1_redirect`（`:821`）和 `check_tier2_cdn_json`（`:835`），失败后在 `:830`、`:844` 打两条 `warn!`。
  - `updater.rs:722-745`：`check_tier3_api_latest_then_list()` 在 `include_prerelease == true` 时除了调用 `check_tier3_api_list`（`:723`）外，还并发/串行多打一次注定 404 的 `GITHUB_API_LATEST`（`:725`），多消耗 1 次 GitHub API 限额。
- **精确修复方案**：
  1. 在 `updater.rs:820` 若 `cfg.include_prerelease` 为 `true`，**直接优先执行 `check_tier3_api_list(&agent, &ua, current_version, true)`**（单请求即可同时拿稳定版与预发布版完整元数据与 notes）。仅当 `tier3` 网络失败/403 限流时，才兜底调用 Tier 1 / Tier 2，并将其在 `include_prerelease == true` 下产生的“无 latest 重定向 / 404”降级为 `debug!`。
  2. 在 `updater.rs:722-746`，若 `list_res` 为 `Ok(_)` 则跳过 `GITHUB_API_LATEST` 请求（省 1 次 API 配额）；仅 `list_res` 失败时才尝试 `GITHUB_API_LATEST`。

### 6.3 `wg-app/src/daemon.rs` 在 `TrayIdle` 下跳过非必要开销的精确行号

| 优化项 | 精确位置 | 现有行为 | 建议改造 |
|---|---|---|---|
| **`HighResTimer` 创建与使用** | `daemon.rs:1577`、`daemon.rs:1901-1908` | 无条件创建 `HighResTimer`，每 tick 均走 `t.sleep_or_cancel(wait_dur, &cancel)`，哪怕空闲且无 UI | 仅在 `session_active \|\| ui_recent` 且 `!cfg.sensors.audio_compat_timer_mode` 时使用 `HighResTimer`；在 `TrayIdle` 改用 `cancel.wait_timeout(wait_dur)`（允许 OS 时钟合并），并在无游戏且 `!is_etw_active` 时将 `wait_dur` 从 `1000ms` 放宽至 `2000ms` |
| **`etw_health` 轮询** | `daemon.rs:64`、`daemon.rs:1665-1691` | 每 `2s` 无条件锁 `ctx.etw` 读 `health_stats()` 并锁 `ctx.etw_health`，即使 `!is_etw_active` 或处于 `TrayIdle` | 改为 `if is_etw_active && (session_active \|\| ui_recent)`（或在 `TrayIdle && is_etw_active` 下放宽至 `30s`）；`!is_etw_active` 时完全跳过 |
| **前台预览（foreground preview）** | `daemon.rs:1825-1847` | 无游戏时只要 `is_etw_active`，每秒必调 `query_foreground_presenting_pid()` + `OpenProcess` + `QueryFullProcessImageNameW` + 锁 `tracker` | 门控为 `if is_etw_active && (ui_recent \|\| cfg.overlay.preview_mode)`；无 UI 且未预览的 `TrayIdle` 完全跳过，保持 `next_fps` 空闲 |
| **顺带发现：空闲全进程枚举** | `daemon.rs:1860-1889` | 每 `1s` 调 `scan_for_game()`（内含 `K32EnumProcesses` + 对全系统每个 PID `OpenProcess`） | `TrayIdle` 下将 `GAME_SCAN_INTERVAL` 从 `1s` 放宽至 `2s`（或 `3s`），显著降低空闲 CPU 尖峰 |
| **顺带发现：重复等待** | `main.rs:240-251` | 对 `--wait-exit-pid` 连续调用了两次 `wait_for_pid_exit`（先 5s 再 15s） | 移除重复的 5s 调用，仅保留 15s |

### 6.4 `wg-storage/src/schema.rs` 幂等迁移 `sessions.is_benchmark` 与诊断包导出路径校验复用

#### A. `sessions.is_benchmark` 幂等迁移
- 现存 `watchgame.db` 与 `schema.rs:15-29` 已核查：`SCHEMA_VERSION = "1"`，`sessions` 共 13 列，无 `is_benchmark` 列。
- 规格：
  1. 在 `SCHEMA_SQL`（`schema.rs:15-29`）的 `sessions` 定义末尾加入 `is_benchmark INTEGER NOT NULL DEFAULT 0`（服务新库），并加索引 `CREATE INDEX IF NOT EXISTS idx_sessions_benchmark ON sessions(is_benchmark, start_time DESC);`。
  2. 在 `init_schema()`（`schema.rs:82`）执行 `SCHEMA_SQL` 后新增幂等迁移函数 `ensure_column_sessions_is_benchmark(conn)`:
     - 查询 `PRAGMA table_info(sessions)` 收集第 2 列（列名），大小写无关检查是否存在 `is_benchmark`。
     - 若不存在，执行 `ALTER TABLE sessions ADD COLUMN is_benchmark INTEGER NOT NULL DEFAULT 0;`（SQLite 常量默认值为 O(1) 元数据操作，零数据重写、兼容旧库全量行）。
  3. 更新 `SCHEMA_VERSION` 为 `"2"`（用 `INSERT OR REPLACE` 在迁移完成后写回 `schema_meta`；若担心老测试断言 `"1"`，先核查现有测试）。
  4. 同步更新 `wg-core/src/model.rs`（`SessionSummary` 与 `ActiveSessionInfo` 加 `#[serde(default)] pub is_benchmark: bool` 保持 IPC 向后兼容）及 `wg-storage/src/store.rs`（`SESSION_SUMMARY_SELECT`、`map_session_summary`、`NewSession`、`start_session`）。

#### B. 复用 `validate_export_output_path` 设计一键诊断包（`.zip`）导出
- 现有实现：`wg-storage/src/export.rs:140-180` 已校验：绝对路径、扩展名匹配、禁止写入 `Windows` / `Program Files` / `Program Files (x86)` / `ProgramData`。
- 重构与加固规格：
  1. 抽取公共函数：
     ```rust
     pub fn validate_output_path_with_ext(expected_ext: &str, output_path: &Path) -> Result<()>
     ```
     `validate_export_output_path(format, output_path)` 改为薄包装直接调用 `validate_output_path_with_ext(format.extension(), output_path)`。
  2. 同步补强两个边界：拒绝 Windows 设备路径前缀（`\\.\`、`\\?\`）与 UNC 远程路径（`\\server\share`）；拒绝路径组件含 `ParentDir`（`..`）。
  3. 诊断包导出接口：`IpcRequest::ExportDiagnosticBundle { output_path: String }`（复用 `IpcResponse::Exported { output_path, byte_count }`），服务端调用 `validate_output_path_with_ext("zip", path)` 并用 `write_file_atomic`（`export.rs:95`）原子落盘。
  4. 诊断包内容白名单（总解压上限 `16 MB`，严格脱敏）：
     - `diagnostics.json`：OS 版本/Build、`is_elevated`、`SelfDiagnostics`、`EtwHealthStats`、CPU/GPU/Disk/Network 当前快照与 `loaded_providers`
     - `config_redacted.toml`：序列化当前配置，清空 `update.custom_proxy_url` 中的凭证（`user:pass@`）及 `reports.weather_city`（若用户未开启位置）
     - `sessions_summary.json`：最近 20 条会话元数据（不含完整样本明细，防止包膨胀）
     - `logs/`：仅最近 2 天日志文件，单文件截尾上限 `1 MB`、总上限 `2 MB`
     - `SHA256SUMS.txt`：包内文件校验清单

---

## 7. 建议实施顺序与验收门槛

1. **第一批（低风险立竿见影，P0）**：
   - `config.rs` 扩充 `blacklist_exes` + `builtin_blacklist_rev` 合并迁移；`session.rs` 加 `WS_CAPTION` 最大化排除、`coverage >= 0.97`、`20 FPS / 45 frames`；`daemon.rs` 过滤 `<3s` 噪点会话。
   - `daemon.rs` 门控 `HighResTimer` / `etw_health` / 前台预览，放宽空闲 `GAME_SCAN_INTERVAL` 至 2–3s。
   - `updater.rs` 在 `include_prerelease == true` 时优先走 `check_tier3_api_list` 并消除 404 `warn!`。
   - `gpu.rs` `enrich_hotspot_only` 补充 `get_tach` + `tach_supported` 一次性熔断。
2. **第二批（准确性与极低占用核心，P0/P1）**：
   - `disk.rs` 接入独立 `PdhDiskSensors`（`\PhysicalDisk(*)`，`disable_drive_scan=true` 同步释放）。
   - `gpu.rs` 接入非 NVIDIA 回退 `PdhGpuEngineCollector`（`\GPU Engine(*)`，`_engtype_` 用 `rsplit_once`）。
   - `engine.rs` + `cpu.rs` + `gpu.rs` + `disk.rs` 实现 `enter_deep_idle()`（30s 触发，卸 `nvapi64`/PawnIO/盘句柄 + `K32EmptyWorkingSet` 30s 冷却）。
   - `etw.rs` 实现 `EtwFpsEngine::set_idle_mode(idle: bool)`（`ControlTraceW(EVENT_TRACE_CONTROL_UPDATE)`，活跃 `10ms` / 空闲 `500ms`，非管理员无操作）。
3. **第三批（功能配套，P1/P2）**：
   - `schema.rs` 幂等迁移 `sessions.is_benchmark`、`export.rs` 抽取 `validate_output_path_with_ext` 并实现诊断包 `.zip` 导出；按实测重载耗时评估是否连带卸载 `nvml.dll`（24.9 MB）。
4. **验收指标**：
   - 20s–45s 空闲 `--minimized`（含过 30s 深休眠）：单核平均 CPU **`<0.5%`**（目标 `<0.3%`），WS **`<15 MB`**（`K32EmptyWorkingSet` 后），句柄稳定 `handle_delta == 0`。
   - 磁盘读写实测：复制小文件期间 `C:`/`D:`（或对应盘符）报告非零 `read_mb_s`/`write_mb_s`/`active_pct`；开启 `disable_drive_scan=true` 后 `disks` 为空且零句柄。
   - 误判回归：`Weixin.exe`、`rustyfiles.exe`、`argus-admin.exe` 及最大化 `WS_CAPTION` 窗口不触发会话；`StarRail.exe` 正常记录。
   - `updater` 日志：`include_prerelease=true` 检查更新零 404 `WARN`。
