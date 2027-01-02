# WatchGame 视觉与交互优化规格书（OPT-PLAN-VISUAL）

> **审查范围**：`docs/ui-preview/01_realtime.png`～`10_overlay_compact_idle.png` 全部10张实拍图，以及当前未提交工作区源码 `crates/wg-app/src/ui/*.rs`、`crates/wg-overlay/src/{layout,renderer,controller}.rs`、`crates/wg-core/src/config.rs`。  
> **性质**：只读诊断规格文档，未改动任何 Rust 源码、配置或打包脚本；保留全部既有 `2026-12-31` 安全与交互修复。

---

## 1. 实拍图总览与问题索引

共检出 **28项** 视觉与交互问题（**P0：5项**、**P1：13项**、**P2：10项**）。

| 编号 | 截图文件名 | 尺寸 | 关键现象摘要 | 优先级 |
|---|---|---|---|---|
| V-01 | `08_overlay_compact_default.png`、`09_overlay_compact_rich.png`、`03_overlay_studio.png` | 315×34 / 740×34 | `CompactBar` 文字左右严重裁切（`FPS`→切`S`、`1%L`→`1%l`、`4120`→`↓120`、`1860`→`l860`、`VRAM`→切`M`） | **P0** |
| V-02 | `08/09/10`（对照 `bg_opacity=0.0`） | — | `bg_opacity=0.0` 纯透明 `TopCenter` 下缺少分组分隔符，`Outline8` 描边偏移未计入裁剪框，易在亮/霓虹背景下贴边发虚或被切 | **P0** |
| V-03 | `06_settings.png` | 1239×798 | `ui.columns(2)` 默认 `top_down_justified` 把「保存常规与报告设置」「启动模拟会话」拉成整栏宽且文字左对齐 | **P0** |
| V-04 | `03_overlay_studio.png` | 1239×798 | `1239×798` 首屏上下两栏底部严重裁切，`背景不透明度` 以下（圆角/字号/毛玻璃/文字边缘/热键/阈值着色）全部滚出视口 | **P0** |
| V-05 | `04_game_lists.png`、`06_settings.png` | 1239×798 | `TextEdit::singleline` 圆角 `10px` 配默认内边距 `(4,2)`，左侧首字贴边裁切（`输`），且无边框描边与背景几乎融为一体 | **P0** |
| V-06 | `08/09/10_overlay_compact_*.png` | — | 常态温度（`52°C`/`67°C`/`71°C`）使用橙琥珀色 `#FFB040`，与警告色 `#FACC15` 过近，弱化真超温信号 | P1 |
| V-07 | `09_overlay_compact_rich.png` | 740×34 | `VRAM` 单位 `G` 用大号 `Value` 字体，`RAM` 单位 `G` 用小号 `Unit` 字体，同排字号不统一；`gpu_fan` 在紧凑条缺 `FAN`/`F` 标签 | P1 |
| V-08 | `01_realtime.png` | 1239×798 | 底部左右卡片高度不一致（左侧「处理器核心与P/E调度」比右侧「磁盘吞吐与网络IO」高约38px）；两段 sparkline 高度分别为 `22px` 与 `28px` | P1 |
| V-09 | `01_realtime.png` | 1239×798 | 「以太网」右侧 `↓0 KB/s ↑0 KB/s` 箭头与数字紧贴（仅约1px）；`NT Time 22.5%` 为晦涩内部术语；`ACPI Thermal Zone (PDH)` 徽章过长挤压右侧 | P1 |
| V-10 | `01_realtime.png`～`07_history_dark.png` | 1239×798 | 顶栏「锁定/预览」共用一个胶囊外框，视觉上误导为互斥分段控件（实际是两个独立开关） | P1 |
| V-11 | `02_history_report.png`、`07_history_dark.png` | 1239×798 | 折线图 Y 轴非整刻度（`200/157/115/72/30`、`25.0/20.8/16.5/12.3/8.1`、`100.0/87.4/74.9/62.3/49.7`）；Tooltip 丢弃 `_unit` 且固定宽 `168px` | P1 |
| V-12 | `02_history_report.png`、`07_history_dark.png` | 1239×798 | `min_fps` 四舍五入为 `48`，与 `1% Low 47.8`/`0.1% Low 47.8` 并列时显得最低帧高于低分位；左栏「清空全部」独占一行左对齐显孤立 | P1 |
| V-13 | `02_history_report.png`、`07_history_dark.png` | 1239×798 | 副图「帧时间·ms」与「温度走势·°C」中 GPU 温度共用 `status_warn_text` 琥珀色，同排撞色；「温度与功耗」Tab 4序列混用单 Y 轴 | P1 |
| V-14 | `01_realtime.png`、`02_history_report.png` | 1239×798 | `charts.rs` 的 `draw_sparkline`/`draw_frametime_chart`/`draw_handle_chart` 缺少悬停十字准星与精确数值 Tooltip | P1 |
| V-15 | `03_overlay_studio.png` | 1239×798 | 「9宫格锚点定位」容器右侧约45%空白浪费；「监控项开关」使用 `horizontal_wrapped` 导致3个孤儿行（`FT 曲线`/`显存`/`天气`） | P1 |
| V-16 | `05_process_monitor.png` | 1239×798 | 进程表 `body_max_h=416.0` 非行高 `36.0` 整数倍，底部行 `25468 DeepSeek Harness.exe` 及按钮被腰斩；「已拉黑」灰字低对比显暗淡 | P1 |
| V-17 | `02_history_report.png`、`07_history_dark.png` | — | 缺少 A/B 双场次对比入口、4区间帧时间分布直方图、`REC`/基准会话标记及详情下区等高卡片（源码 `报告解读` 远矮于 `详细数据`） | P1 |
| V-18 | `03_overlay_studio.png`、`04_game_lists.png`、`06_settings.png` | — | 缺少 Per-Game Profile 分游戏浮窗方案 UI、Alert 告警配置 UI、系统自检一键诊断导出按钮 | P1 |
| V-19 | `01_realtime.png` | 1239×798 | 顶栏与状态卡重复显示 `游戏待机`；`显存 2.2/6G` 与 `12.8 GB` 单位格式不统一；`29W`/`27.9W`/`限 89W` 小数位不统一 | P2 |
| V-20 | `01_realtime.png` | 1239×798 | 刚启动仅1～2个相同采样点时 Sparkline 退化为贴底/平直单线，视觉空洞；顶部3张 KPI 卡片竖向留白偏多 | P2 |
| V-21 | `02_history_report.png` | 1239×798 | 出现 `rustyfiles.exe` 非游戏误判会话（**后端根因见 `OPT-PLAN-BACKEND.md` 黑名单与启发式规则**）；左侧会话列表仅3条时下方大面积留白 | P2 |
| V-22 | `03_overlay_studio.png` | 1239×798 | `draw_preview_backdrop` 深色夜景仅有2个纯色大圆、浅色雪地仅1个白圆+半块矩形，缺乏模拟 HUD/高亮纹理以检验 `bg_opacity=0.0` 可读性 | P2 |
| V-23 | `04_game_lists.png` | 1239×798 | 白名单/自定义路径/进程监控缺少搜索筛选框（仅黑名单有 `blacklist_filter`）；64项纯文本行信息密度低、缺游戏首字图标与方案徽章 | P2 |
| V-24 | `05_process_monitor.png` | 1239×798 | 表头「操作」与下方3个不等宽按钮（52/72/62）视觉微偏；多行 `CPU 占用` 同为 `7.4%`（采样精度提示，需与后端核对） | P2 |
| V-25 | `06_settings.png` | 1239×798 | 「保存常规与报告设置」位于左卡内却同时保存右卡设置，作用范围易误解；`开机延迟启动` 禁用态滑块圆点过淡 | P2 |
| V-26 | `06_settings.png` | 1239×798 | 驱动优化区 `GPU 功耗优先显示瞬时值 (NVML 186)` 含内部编号 jargon，缺少 tooltip 解释；顶部子标签右侧大面积空白 | P2 |
| V-27 | `04_game_lists.png` | 1239×798 | 列表存在未保存变更时，「保存名单」按钮无脏状态角标/圆点提示 | P2 |
| V-28 | `07_history_dark.png` | 1239×798 | `history_page.rs` 存在未用变量 `let _ = (before, ...)` 与 `_unit`；`mod.rs` 从 `2026-12-31` 验收的395行涨至739行，`widgets.rs` 达937行 | P2 |

---

## 2. 重点诊断 A：浮窗 HUD（聚焦 `bg_opacity = 0.0` 纯透明 `TopCenter` 横条）

### 2.1 [P0] V-01：`CompactBar` 字号偏移与测宽 `FormatSet` 失配导致全线裁切

- **截图证据**：`08_overlay_compact_default.png`（`FPS` 的 `S` 右缘切掉）、`09_overlay_compact_rich.png`（`FPS`、`1%L`→`1%l`、`4120`→`↓120` 左切半个 `4`、`1860`→`l860` 左切 `1`、`VRAM` 切掉 `M`）、`03_overlay_studio.png`（内嵌 Direct2D 预览同样切掉 `S`）。
- **源码定位**：
  - `crates/wg-overlay/src/layout.rs:1357`：`build_compact_bar` 将 `font_delta` 强制加了 `+1.5`：`let font_delta = clamp_font_size_delta(config.font_size_delta + 1.5);`。
  - `crates/wg-overlay/src/renderer.rs:819-832`：`build_measured_scene` 只按原始 `config.font_size_delta` 调用 `self.ensure_formats(eff_scale, &config.font_family, font_delta)?`，构建了偏小一档的 `FormatSet`（`Tag 10.5px`/`Value 12.5px`）。
  - `crates/wg-overlay/src/renderer.rs:469-495`：`DWriteMeasurer::measure_width_with_delta` 直接使用 `self.formats.get(role, TextAlign::Left)`，忽略传入的 `font_size_delta`（仅用于 tracking），因此返回的是 `0.0` 偏移宽度。
  - `crates/wg-overlay/src/renderer.rs:871-873`：`render_scene` 又按 `scene.font_size_delta`（即 `+1.5`，`Tag 12.0px`/`Value 14.0px`）重建更大的 `FormatSet`。
  - `crates/wg-overlay/src/renderer.rs:1418-1455`：`draw_text_with_edge` 以 `label.rect.w` 建 `TextLayout` 并启用 `D2D1_DRAW_TEXT_OPTIONS_CLIP`，放大 ~13% 的字形被硬裁在旧框内；左对齐标签切右边，右对齐 4 位数字（`4120`/`1860`）顶满 `"9999"` 槽位后切左边。
- **修改方案**：
  1. 在 `crates/wg-overlay/src/layout.rs` 新增共享纯函数 `pub fn effective_font_size_delta(preset: OverlayPreset, configured: f32) -> f32`（`CompactBar` 返回 `clamp_font_size_delta(configured + 1.5)`，其余返回 `clamp_font_size_delta(configured)`），供 `build_compact_bar` 与 `renderer.rs:824` 共用，**单一真相来源**。
  2. `renderer.rs:824-832` 改用 `effective_font_size_delta(config.preset, config.font_size_delta)` 调用 `ensure_formats`。
  3. `DWriteMeasurer::measure_width_with_delta` 改为取 `metrics.widthIncludingTrailingWhitespace.max(metrics.width)` 并额外读取 `layout.GetOverhangMetrics(&mut overhang)`，叠加 `overhang.left.max(0.0) + overhang.right.max(0.0)` 防斜体/粗体越界。
  4. `renderer.rs:1441, 1455` 对 `draw_text_with_edge` 取消水平强裁剪（或将绘制框左右各外扩 `pad_x = edge_pad_px(edge, scale)`：`Shadow` `1.2*s`、`Outline4` `1.4*s`、`Outline8` `1.8*s`，并在 `TextAlign::Right` 时保持右缘对齐、`x` 向左补偿 `pad_x`、`w` 加 `2*pad_x`），同时给 `CompactBar` 的 `pad_x` 从 `11.0 * s` 微增至 `12.0 * s`，保证 `Outline8` 描边绝不贴窗边。
  5. 在 `selftest.rs` `render-overlay` 回归测试中加入像素/布局边界断言：`label.rect.x >= 0.0`、`label.rect.right() <= scene.width as f32`，以及 `DWriteMeasurer` 测宽与渲染 `FormatKey.font_delta_tenths` 必须相等。
- **预期影响**：`08_overlay_compact_default.png` 宽度将从 `315px` 自然增至约 `345～360px`，`09_overlay_compact_rich.png` 从 `740px` 自然增至约 `810～850px`，高度保持 `34px` 不变（`DPI 1.5x` 保持 `51px`）。

### 2.2 [P0] V-02：`bg_opacity = 0.0` 纯透明 `TopCenter` 横条可读性、描边与分隔符

- **对照源码**：`layout.rs:487-513` (`resolve_text_edge`)、`layout.rs:833-876` (`build_palette`)、`layout.rs:1600-1691` (`build_compact_bar`)、`renderer.rs:1460-1495` (`draw_text_with_edge`)。
- **实机对比分析（`08`/`09`/`10` 实拍为 `bg_opacity=0.86` 深底，用户实机偏好为 `bg_opacity=0.0` 纯透明 `TopCenter`）**：
  1. **描边策略**：`resolve_text_edge` 在 `CompactBar && opacity < 0.60` 时自动选 `TextEdgeStyle::Outline8`（合理，优于模糊 `Shadow`）。但在 `renderer.rs:1475-1486` 中，8向描边 `t = (1.2 * scale).clamp(1.0, 2.8)`、`d = t * 0.7`、`ink_card=rgba(0,0,0,0.92)`、`ink_diag=rgba(0,0,0,0.80)` 在以下2类背景仍有风险：
     - **亮雪地/天空 HUD（`TopCenter` 常落于游戏天空区域）**：`°C`、`%`、`MHz`、`ms` 等细笔划配 `1.2px` 纯黑轮廓在 `Grayscale AA` 下边缘对比锐利，但若无 `1px` 扩框，描边右/下像素可能被 `D2D1_DRAW_TEXT_OPTIONS_CLIP` 啃掉（V-01 协同修复）。建议 `opacity < 0.15` 时微调 `t = (1.15 * scale).clamp(1.0, 2.4)`、`ink_card = rgba(8,10,16,0.96)`、`ink_diag = rgba(8,10,16,0.88)`（深藏青黑比纯死黑更顺眼，抗白底更稳）；`Outline4` 维持 `t = (1.05 * scale)` 用于 `100%` DPI 偏爱极细线条的用户。
     - **深暗背景**：`bg_opacity=0.0` 时 `Outline8` 几乎与背景融合、不显脏；`bg_opacity >= 0.60` 时继续走 `Shadow`，保持底板干净。
  2. **分组分隔符缺失**：`2026-12-31` 重构把 `CompactBar` 的 `dividers` 改为空 `Vec::new()`（`layout.rs:1691`），仅靠 `group_gap = 13.0 * s` 留白。在 `bg_opacity = 0.86` 有底板时尚可，但 **`bg_opacity = 0.0` 纯透明且贴在复杂游戏画面上时，失去底板边界后 `CPU 67°C 28% GPU 71°C 86%` 会和背景纹理混连，分组辨识度骤降**。
     - **修复**：当 `pal.opacity < 0.25`（或新增可选开关）时，在 `CompactBar` 各组间恢复 **1px 细竖线分隔符**（高度 `12.0 * s`，垂直居中 `y1 = (base_h - 12.0) * 0.5 * s`，颜色 `rgba(255,255,255,0.42)` 并配右侧 `1px` 暗影线 `rgba(0,0,0,0.65)`），或在组间加带描边的 `|`/`·`（优先双层 1px 竖线，比字符更锐利且不占宽）。此时 `group_gap` 设为 `15.0 * s`，分隔线位于正中（两侧各 `7.5 * s`）。
  3. **`TopCenter` 安全边距**：纯透明横条 `offset_y=0` 时直接贴屏幕顶像素，1080p/1440p 上 `Outline8` 上缘易紧贴显示器黑边。建议默认 `TopCenter` 新配置推荐 `offset_y = 6.0`（保留用户已有 `0.0` 配置不强改，但在 `render_scene` 内确保字形顶边距 `>= 2.0 * s`）。
  4. **模块内对齐与空白**：`build_compact_bar` 中标签→数值间距 `5.5`、数值→指标间距 `metric_gap = 9.0`、单位间距 `1.6` 节奏合理；建议 `1%L`/`0.1%L` 标签与其数值间距从 `4.0` 微增到 `4.5`，`CPU`/`GPU` 后的首指标间距 `5.5` 统一到 `6.0`，`pad_x` 固定 `12.0 * s` 左右对称。

### 2.3 [P1] V-06 & V-07：语义色板与单位/标签一致性

- **源码定位**：
  - `layout.rs:35, 1330-1339` (`COMPACT_AMBER_U8 = #FFB040`, `compact_temp_color`)
  - `layout.rs:1491-1496` (`gpu_fan` 无前缀标签)
  - `layout.rs:1511` (`VRAM` 用 `push_value` 把 `G` 渲染成 `Value` 大字) vs `layout.rs:1542` (`RAM` 用 `push_unit("G")` 小字)
- **修改方案**：
  1. **常态温度色退热**：`compact_temp_color` 在 `< temp_warn_c`（默认 `<75°C`）时不再使用预警橙 `#FFB040`，改为柔和冷静色（如 `#E2E8F0` 银白或 `#67E8F9` 冰青，推荐 **`#E2E8F0` 配 `Outline8`** 以减少与蓝色占用率冲突并保留「白=正常 / 黄=注意 / 红=告警」的清晰梯队；或 `#A5F3FC` 清凉冰青）；`[temp_warn_c, temp_crit_c)` 用 `#FACC15` 琥珀黄；`>= temp_crit_c` 用 `#F87171` 珊瑚红（或见 §2.5 柔光告警）。功率 `W` 保留 `#FFB040` 或 `#FDBA74` 暖橙区分。
  2. **统一 `VRAM` 单位**：`layout.rs:1511` 将 `format_gb_pair` 拆成数值 `"4.7/6"`（`FontRole::Value`，模板 `"88.8/88"`）+ `push_unit(&mut g, "G", col)`（`FontRole::Unit`），与 `RAM` 及 `DetailedCard` 风格对齐。
  3. **补充 `gpu_fan` 前缀**：`layout.rs:1491` 增加 `push_span(&mut g, "F", "", FontRole::Label, muted, gap, TextAlign::Left, 0.0)`，紧接 `62%`（间距 `2.0`），避免把风扇百分比误读为第二组占用率。
  4. **基线微调**：`Unit` 的 `y_offset` 从 `0.6` 调为 `0.75`，`Label`（`1%L`/`0.1%L`）`y_offset` 从 `0.2` 调为 `0.5`，与 `Value` 视觉中线更贴齐；`09_overlay_compact_rich.png` 中的 `↓` / `↑` 在 `NET` 组改成 `"↓ {}  ↑ {}"` 或双 Span 保持 `2px` 间隔。

### 2.4 新增规格：`REC 24s` 红色 Benchmark 录帧徽章

用于在游戏内录制 1% Low/帧时间基准片段时提供一眼可辨、不遮挡准星的录帧状态指示。

| 维度 | 精确规格 |
|---|---|
| **触发条件** | `MetricsSnapshot` 扩展可选字段（例如 `benchmark_elapsed_secs: Option<u32>`，由后端录帧状态机驱动；仅在 `Some(secs)` 时渲染，非录制态零宽度开销、零像素占用） |
| **CompactBar 位置** | 作为 **Group 0** 插入横条最左侧（`FPS` 之前），后跟 `group_gap`（纯透明模式下带 `1px` 双层竖分隔符），确保视觉扫描第一眼即感知正在录帧 |
| **MinimalFps / DetailedCard / FullMonitor 位置** | `MinimalFps` 放左侧前置徽章；`DetailedCard`/`FullMonitor` 放标题栏右上角 `badge` 左侧，保持卡片宽度不跳变（预留固定 `REC 999s` 模板槽） |
| **几何与排版** | 胶囊高度 `18.0 * s`（垂直居中于 `base_h = 32.0 + delta*1.2` 行内），内边距左右 `6.5 * s`，圆角 `9.0 * s`（全圆胶囊）；内部元素：`6.0 * s` 实心圆点 + `4.0 * s` 间距 + `"REC"`（`FontRole::Label` 加粗、`+0.04em` tracking）+ `3.5 * s` 间距 + `"{secs}s"`（`FontRole::Small` 等宽 `tnum`，模板 `"999s"`，`>=60s` 切 `"{m}:{ss}"` 模板 `"99:99"`） |
| **色板（深底 / `bg_opacity=0.0` 纯透明均高对比）** | 徽章底 fill：`#991B1B` @ `88%`（`rgba(153,27,27,0.88)`）；边框 `1px`：`#F87171` @ `75%`（纯透明下把底 fill 提至 `92%` 并绕 `1px` 暗影外圈 `rgba(0,0,0,0.65)`，白亮雪地/霓虹场景下对比度均 `>= 7.5:1`）；圆点：`#FF4D4F` 亮红（录帧中每 **1s 整秒**随 `secs` 奇偶做实心/60% 亮度切换——**零额外定时器**，完全随 `OverlayScene` 1Hz 变化触发差量缓存刷新，绝不引入 60Hz 动画耗电！）；文字：`#FFFFFF`（`REC`）/`#FEE2E2`（秒数），无须 `Outline8` 改用 `edge_override: Some(TextEdgeStyle::Shadow)` 避免实底胶囊内文字发黑糊边 |
| **Scene 契约扩展** | 在 `OverlayScene` 新增可选 `pills: Vec<DrawPill>`（含 `rect`, `radius`, `fill`, `stroke`, `dot: Option<(f32, f32, f32, RgbaColor)>`）并在 `PartialEq` 中自然参与 `OverlayScene` 差量缓存；无录帧时 `pills` 为空 `Vec`，零开销 |

### 2.5 新增规格：超温 / 掉帧柔光告警着色

当触发 Alert 阈值（CPU/GPU 温度超危险线、或 FPS 低于告警线/帧时间连续尖峰）时，在不闪烁、不惊吓玩家前提下提供温和的外周注意引导。

| 告警级别 | 触发语义 | 数值色 | `bg_opacity >= 0.25`（有底板） | `bg_opacity < 0.25`（纯透明 `TopCenter` 专项） |
|---|---|---|---|---|
| **正常** | 未超线 | `FPS` 绿 `#4ADE80` / 温度 `#E2E8F0` | 常规边框 `white @ 14%` | 无底无光，仅 `Outline8` |
| **注意（Warn）** | 温度 `[warn, crit)` 或 FPS `[crit, warn)` | `#FACC15` 琥珀黄 | 边框切 `#FACC15 @ 45%`；底部/顶部 `2px` 细柔光条（`#FACC15 @ 60%` 水平渐变向两端淡出为 `0%`） | **不铺满大面积底板**（尊重纯透明偏好）：仅在告警模块正下方绘一条 `2.0 * s` 高、`#FACC15 @ 85%` 圆角微光短下划线（配 `1px` 黑底衬），数值变 `#FACC15` |
| **严重（Crit）** | 温度 `>= crit` 或 FPS `< crit` / 连续掉帧 | `#F87171` 珊瑚红 | 底板边缘叠加 2层柔和内发光（外层 `plate.border` 变 `#EF4444 @ 70%`，内层 `1.5px` 渐变晕染 `#EF4444 @ 18%→0%`），顶部 `2.0 * s` 红色渐变指示条 | 告警模块数值切 `#FF6B6B`；模块下方绘 `2.5 * s` 高 `#EF4444` 微光胶囊条 + 对应模块背后叠加极轻水平径向/线性柔光椭圆（中心 `#7F1D1D @ 38%` → 边缘 `0%`，不产生矩形色块边界），确保纯透明偏好不破坏且亮白雪地也瞬间可见 |
| **刷新与性能** | 禁止高频呼吸动画 | — | 仅在告警等级状态跳变或阈值切换时更新 `OverlayScene` 字段 `alert_glow: Option<AlertGlow>`（含 `level`, `target_span: Option<(f32, f32)>`），维持差量缓存静止帧 0 CPU/GPU 开销 | 同左 |

> **色板 WCAG 校核**：`#FF6B6B` 配 `rgba(8,10,16,0.96)` `Outline8` 在纯白背景（`#FFFFFF`）下轮廓对比度 `19.4:1`，文字与深描边内部亮度差 `6.9:1`；`#FACC15` 与深描边亮度差 `13.2:1`，满足游戏高亮场景辨识度。

---

## 3. 重点诊断 B：MIUIX 主界面 5 页 + 浅/深色逐页诊断

### 3.0 全局框架（侧边栏 / 顶栏 / 通用控件）

| 编号 | 截图 | 源码位置 | 问题 | 修改方案 | 优先级 |
|---|---|---|---|---|---|
| V-10 | `01`～`07` | `crates/wg-app/src/ui/mod.rs:520-561` | 「锁定/已锁定」与「预览/预览中」被包在同一个 `Frame::new().fill(p.bg_surface)` 胶囊里，长得像互斥分段开关 | **保持 `header_action_buttons` 函数签名、`HeaderAction` 枚举、`HeaderButtonRects` 及测试不变**；将内部 `Frame` 改为 `ui.horizontal` 间距 `6.0` 的**两个独立胶囊按钮**，分别配14px矢量锁图标/眼睛图标及 `stroke` 区分激活态（`primary_soft + primary_accent 1px` 描边）与未激活态（`bg_surface + border_hairline`） | **P1** |
| V-05 | `04`、`06` | `crates/wg-app/src/ui/theme.rs:377, 390-414` | `egui::TextEdit` 沿用全局 `corner_radius = 10` 配默认 `margin = (4,2)`，左侧首字被圆角切边；`bg_stroke = border_hairline`（浅色 `#E3E6EC` 对 `#FFFFFF` 仅 `1.24:1`）几乎隐形 | 在 `widgets.rs` 新增统一封装 `miuix_text_edit(ui, p, text, hint, width)`：固定 `margin(Margin::symmetric(10, 6))`、`corner_radius(RADIUS_CONTROL)`、`bg_fill(p.bg_surface)`（在 `inset` 内）或 `p.bg_inset`（在卡片内）、默认描边 `border_control`（或 `blend(border_hairline, border_control, 0.5)` 确保清晰可见）、聚焦描边 `1.4px primary_accent`；替换 `games_page.rs:217, 230` 与 `settings_page.rs:263, 412` | **P0** |
| V-19a | `01` | `crates/wg-app/src/ui/mod.rs:505-510`、`overview.rs:144-175` | 顶栏右侧显示 `• 游戏待机`，下方首张卡片又显示 `• 游戏待机 · ETW 需管理员提权`，冗余重复 | 顶栏仅在**游戏进行中**显示会话徽章（`StarRail.exe · 12:30`）；待机态顶栏留空不重复，把 `游戏待机 · ETW 需管理员提权` 统一留在首屏状态条 | P2 |

### 3.1 实时监控页（`01_realtime.png`，`overview.rs` + `charts.rs`）

1. **[P1] V-08 底部双栏卡片不等高 & Sparkline 不对齐**
   - **定位**：`overview.rs:125, 654-740, 745-875`；`theme.rs:32` (`OVERVIEW_BOTTOM_CARD_H = 236.0`)。
   - **现象**：左卡「处理器核心与P/E调度」内容实际高约 `254～262px`，右卡「磁盘吞吐与网络IO」仅 `212～236px`，底边明显台阶；右卡内磁盘 sparkline 高 `22.0px`，网络 sparkline 高 `28.0px`。
   - **修改**：将 `OVERVIEW_BOTTOM_CARD_H` 提升为 `260.0`（游戏态同步 `232.0`），左卡 `bar_h` 固定 `(min_h - 126.0).clamp(96.0, 128.0)`；右卡 `overview_disk_scroll` `max_height` 扩至 `80.0`，**磁盘与网络两段 sparkline 统一为 `30.0px`**，确保底边像素级齐平。
2. **[P1] V-09 网络箭头贴字、晦涩 `NT Time`、过长 ACPI 徽章**
   - **定位**：`overview.rs:735`、`overview.rs:856`、`overview.rs:664-666`。
   - **修改**：
     - `overview.rs:856` 改为 `"↓ {}  ↑ {}"`（箭头后加半角空格），并拆分下载/上传两段彩色读数（下载 `primary_text`、上传 `status_ok_text`）提高扫读速度；
     - `overview.rs:735` 将 `NT Time {t_pct:.1}%` 改为 `时间占比 {t_pct:.1}%`，并加 `on_hover_text("OS % Processor Time（传统口径），与主读数 % Processor Utility（超频归一化）对照")`；
     - `overview.rs:664-666` 对含 `"ACPI Thermal Zone"` 的徽章缩写显示为 `"ACPI 回退"`，完整来源字符串放 `on_hover_text`。
3. **[P2] V-19b & V-20 单位一致性 & 启动冷态 Sparkline**
   - **定位**：`overview.rs:514-540`、`overview.rs:599`、`charts.rs:64-69`。
   - **修改**：
     - GPU 卡片 `显存 2.2/6G` 统一为 `显存 2.2/6.0 GB`（或全局统一 `G`/`GB` 一套规则）；`29W` 与 `限 89W` 精度与 `CPU 27.9W` 统一（保留1位或整数，建议功耗统一整数瓦特 `28W`/`29W`/`限 89W`）；
     - 内存色 `Color32::from_rgb(0xEC, 0x48, 0x99)` 迁入 `MiuixPalette` 新语义令牌 `ram_accent` / `disk_accent` / `vram_accent`，并跑通 `theme.rs` WCAG 单元测试；
     - `draw_sparkline` 当 `data.len() < 3` 时在左下方渲染极淡提示 `"采样预热中…"` 并画右端当前值圆点（半径 `2.5px`），消除冷启动单条横线的空洞感。

### 3.2 历史报告页（`02_history_report.png`、`07_history_dark.png`，`history_page.rs`）

1. **[P1] V-11 Y 轴整刻度算法修复 + Tooltip 补全单位与防裁切**
   - **定位**：`history_page.rs:766-785`、`history_page.rs:723` (`_unit`)、`history_page.rs:826-858`。
   - **现象**：`y_lo` 未按步长取整，导致 `200/157/115/72/30`、`25.0/20.8/16.5/12.3/8.1`、`100.0/87.4/74.9/62.3/49.7` 难读刻度；Tooltip 输出 `87.10` 无单位，宽固定 `168px`，且 `Thermal` Tab 同时画 `°C` 与 `W` 共用一根 Y 轴导致功耗曲线压扁。
   - **修改**：
     - 实现 `nice_ticks(lo, hi, 4) -> (f32, f32, f32)`：先求粗步长 `raw_step = (hi - lo) / 4.0`，量化到 `{1, 2, 2.5, 5, 10} * 10^k` 得 `step`，再 `y_lo = (lo / step).floor() * step`、`y_hi = y_lo + step * 4.0`（可保 `y_lo >= 0.0`），确保刻度永远是 `0/50/100/150/200`、`5/10/15/20/25`、`40/55/70/85/100` 这类干净数字；
     - 将 `_unit` 改为每个 `ChartSeries` 自带 `unit: &'a str`（`"FPS"`/`"ms"`/`"%"`/`"°C"`/`"W"`）与 `decimals: usize`；Tooltip 宽度按最长 `label + value + unit` 实测并限 `[148.0, 260.0]`；绘制到 `ui.ctx().layer_painter(Order::Tooltip, ...)` 而非被 `ui.painter_at(rect)` 裁剪的画笔，彻底避免小图（`132px` 高）内 Tooltip 被切；
     - `Thermal` Tab 启用**双 Y 轴**（左轴 `°C` 实线、右轴 `W` 虚线并在右侧留 `42px` 刻度栏），互不压扁。
2. **[P1] V-12 `min_fps` 精度错觉 & 「清空全部」孤儿换行**
   - **定位**：`history_page.rs:219-243`、`history_page.rs:413, 517`。
   - **修改**：
     - 「最低帧率」与「最高帧率」改为 `{:.1}`（如 `47.8`、`103.2`）或当 `min_fps < fps_1_low` 时保证小数一致，杜绝 `最低 48 > 1% Low 47.8` 的反直觉显示；
     - 左栏顶部标题行改为：左侧 `历史报告 [3]`，右侧依次紧凑放置 **`清空`**（幽灵文字/icon 按钮，仅悬停或点击确认态转红）与 **`刷新`**，把 `清空全部` 收回同一行，列表上移约 `28px`。
3. **[P1] V-13 副图配色去撞色 & 下区等高卡片**
   - **定位**：`history_page.rs:467-492`、`history_page.rs:497-535`。
   - **修改**：
     - 副图「帧时间 · ms」改用 `primary_accent`（蓝）或新增 `frametime_accent`（靛青/蓝紫 `#6366F1` 浅 / `#818CF8` 深），与「温度走势 · °C」中 `CPU #EF4444`/`GPU #F59E0B` 明确区隔；
     - 「报告解读」与「详细数据」统一用 `miuix_card_min_height(..., 286.0)` 对齐底边，左卡底部可顺势容纳「4区间帧时间分布直方图」简版汇总（见 §3.6.3）。
4. **[P2] V-21 左栏留白与会话识别标**
   - **定位**：`history_page.rs:258-325`。
   - **修改**：在会话卡片标题旁支持 **`基准`** 徽章（对应未来 `is_benchmark` 字段，红/青语义色）与 **`对比 A`/`对比 B`** 微标；列表上方可加极轻量搜索/仅看基准筛选胶囊；左侧仅少数会话时卡片底部可紧凑展示「统计概览（总时长/平均均帧）」，减少左栏空白。

### 3.3 浮窗配置页（`03_overlay_studio.png`，`overlay_page.rs`）

1. **[P0] V-04 首屏上下两栏底部裁切**
   - **定位**：`overlay_page.rs:349-475`、`theme.rs:34-35` (`STUDIO_PREVIEW_H = 176.0`, `STUDIO_CARD_MIN_H = 430.0`)。
   - **现象**：`1239×798` 中顶栏+操作卡+预览舞台占掉约 `376px`，下方左右两栏只露出不到一半，用户最关心的「背景不透明度、圆角、字号微调、文字边缘、全局热键、阈值着色」全部不可见。
   - **修改**：
     1. 预览舞台高度改为**按预设自适应**：`CompactBar`/`MinimalFps` 用 `112.0px`，`DetailedCard` 用 `168.0px`，`FullMonitor` 用 `204.0px`（较现行省下 **64px** 垂直空间，且横条不会悬浮在巨大黑洞上）；
     2. 顶部开关条与 `应用并保存` 高度收紧为 `inner_margin: Margin::symmetric(14, 7)`（省 `6px`）；
     3. 左卡内 `9 宫格锚点定位` 改为**双栏并排**：左半占 `192px` 放3×3网格（按钮缩为 `52×24`），右半直接放 **`目标显示器` 下拉 + `文字边缘`（智能/阴影/4向/8向）+ `毛玻璃质感底板` 开关**（省 **~100px** 高度并彻底消灭右侧45%灰区浪费，见 V-15）；
     4. 左卡滑块区行距 `item_spacing.y = 3.0`，滑块高 `20.0px`（在 `overlay_page.rs` 紧凑密度下）。
     - **净收益**：`CompactBar` 模式下左卡几乎全部设置（至字体/文字边缘，仅热键按需滚）及右卡全部开关+阈值着色首屏完整可见！
2. **[P1] V-15 「监控项开关」消灭孤儿行**
   - **定位**：`overlay_page.rs:667-722`。
   - **修改**：把4个组的 `ui.horizontal_wrapped` 替换为固定 **3列 `egui::Grid`**（或宽度 `>=500px` 时4列，`id_salt` 独立，列宽均分）：
     - 帧率（5项 → 3+2 整齐对齐）；处理器（5项 → 3+2 整齐对齐）；显卡（6项 → **3×2 完美对齐**）；系统（6项 → **3×2 完美对齐**）。
     - 也可把开关改为紧凑胶囊勾选Chip（或维持 `miuix_switch` 略微收窄间距至 `10px`），节省约 `36px` 垂直空间并消除参差不齐。
3. **[P2] V-22 预览舞台背景真实度**
   - **定位**：`overlay_page.rs:768-791`。
   - **修改**：将 `draw_preview_backdrop` 的两个纯色圆升级为贴近真实游戏的渐变模拟背景（`DarkGame`：深蓝夜空→地平线微光+模拟浅色HUD标线；`LightSnow`：高亮雪原斜坡+强反光云块，专门压测 `bg_opacity = 0.0` 下 `Outline8` 可读性；`HighContrastNeon`：霓虹紫/青/橙斜带+细亮网格）。**严禁**对嵌入舞台应用 `controller.rs` 的 `0.86` 透明保底——用户在舞台拉到 `0%` 透明时必须看到真实纯透明效果！

### 3.4 游戏与进程页（`04_game_lists.png`、`05_process_monitor.png`，`games_page.rs`）

1. **[P0] V-05 输入框首字裁切与隐形边框**：按 §3.0 统一替换为 `miuix_text_edit`。
2. **[P1] V-16 进程表行裁切与禁用态对比度**
   - **定位**：`games_page.rs:403` (`body_max_h = 416.0`)、`games_page.rs:651` (`ActionKind::Disabled`)。
   - **修改**：
     - `body_max_h` 设为行高 `36.0` 的整数倍（动态计算 `(ui.available_height() - 96.0).max(216.0)` 向下取整到 `36.0` 的倍数，在 `1239×798` 中约为 `360.0` = 整10行，绝不腰斩 `DeepSeek Harness.exe`）；
     - `ActionKind::Disabled`（「已拉黑」/「已加入」）改用 `bg_inset` 底 + `text_secondary` 字（浅色 `#525864` 对 `#ECEFF3` 对比度 `6.1:1`，高于原 `text_tertiary` 的边缘值 `4.6:1`），并保留浅虚线/细边框表示不可点。
3. **[P2] V-23 & V-24 & V-27 搜索框、密度、脏状态与表头微偏**
   - **定位**：`games_page.rs:212-240, 260-325, 572-610`。
   - **修改**：
     - 为「白名单」「自定义路径」「进程监控」补齐统一搜索输入框（与「黑名单」共用 `list_filter`）；
     - 白名单/自定义路径列表行高度收紧为 `34px`，左侧加 `22×22` 圆角首字母徽标（与历史报告视觉语言一致），右侧在「移除」旁预留「浮窗方案」胶囊（见 §3.6.4）；
     - `TableCols` 表头「操作」居中计算改为对齐3个操作按钮整体视觉重心，并检查当 `show_threads == false` 时 `mem_right` 与 `actions_x` 的间距（当前为 `24px`，应统一为 `12px`）；
     - 维护 `lists_dirty = ctx.state.config.as_ref().is_some_and(|c| c.game_detection != ctx.draft_config.game_detection)`：有未保存增删时，「保存名单」文案变为 `保存名单 •` 并切 `Primary` 高亮，无变更时降为 `Tonal` 弱化。

### 3.5 设置与更新页（`06_settings.png`，`settings_page.rs` + `settings_extra.rs`）

1. **[P0] V-03 按钮被 `ui.columns(2)` 拉伸畸变**
   - **定位**：`settings_page.rs:205-218`（「保存常规与报告设置」）、`settings_page.rs:271-297`（「启动模拟会话」/「停止模拟会话」）。
   - **根因**：`egui::Ui::columns` 内层布局为 `Layout::top_down_justified(Align::Min)`，导致直接放置的 `egui::Button` 宽撑满整栏、圆角成巨型胶囊、文案左对齐。
   - **修改**：外层包裹 `ui.horizontal(|ui| { ... })`（可右对齐或左对齐），使按钮恢复设计尺寸 `148×30` 与 `112×30`，文案居中。
2. **[P2] V-25 保存按钮归属清晰化 & 禁用滑块**
   - **定位**：`settings_page.rs:78-87, 145-218, 225-320`。
   - **修改**：
     - 将「保存常规与报告设置」移至顶部子标签卡片右侧（`ui.with_layout(right_to_left)`），与「浮窗配置」`应用并保存` 和「游戏与进程」`保存名单` 位置100%统一；同时左/右两栏卡片得以严格等高收尾；
     - `开机延迟启动` 滑块及快捷档在 `!g.autostart` 时显式用 `ui.add_enabled_ui(g.autostart, ...)` 降低透明度并提示「开启开机自启动后可调」。
3. **[P2] V-26 Jargon 清理**
   - **定位**：`settings_extra.rs:79`。
   - **修改**：文案简化为 `GPU 功耗优先显示瞬时值`，并在 `on_hover_text` 说明 `优先读取 NVML 瞬时功率（Field 186）；关闭时回退平均功率`，保留简洁界面。

---

## 4. 新增交互与功能 UI 规格（重点诊断 B 专项）

### 4.1 交互式悬停十字准星与精确数值 Tooltip（`charts.rs` + `overview.rs` + `history_page.rs`）

统一交互行为与视觉令牌：竖向十字准星 `1px` `border_control` 实线（或 `120` alpha 虚线），曲线交点画「外白/暗底圈 `4.5px` + 内系列色圆 `3.0px`」，浮窗使用 `LayerId::new(Order::Tooltip, ...)` + `p.bg_surface` + `1px p.border_control` + `p.popup_shadow` + `RADIUS_SMALL=8px`，避免被图表边界裁剪；左右自动翻转避让指针。

| 图表函数 | 文件位置 | 交互规格 | 显示字段 |
|---|---|---|---|
| `draw_sparkline` | `charts.rs:31-98` | 新增可选参数 `meta: Option<SparklineMeta<'_>>`（含 `unit: &str`, `decimals: usize`, `sample_interval_ms: u64`, `label: &str`）；悬停时按 `hp.x` 反算索引 `idx`，画十字竖线+高亮圆点+精简 Tooltip（宽度自适应） | `"-14s · 21.9 %"` / `"-8s · 14.2 MB/s"` / `"-5s · 1.2 MB/s"` |
| `draw_frametime_chart` | `charts.rs:100-206` | 同上；将 `16.7ms`/`33.3ms` 阈值对比状态写入 Tooltip 徽标（流畅/偏高/卡顿） | `"#42 · 8.3 ms (≈120 FPS)"` + 状态色标签 |
| `draw_core_bars` | `charts.rs:208-297` | 将简陋 `resp.on_hover_text` 升级为高亮当前柱（加 `1.2px primary_accent` 外描边）+ 统一样式 Tooltip | `"逻辑核 #5 (P核) · 72.4% · 4.50 GHz"` |
| `draw_handle_chart` | `charts.rs:303-416` | 悬停十字准星 + 距 `baseline` 实时差值 | `"点位 #18 · 242 句柄 (Δ +2)"` |
| `draw_line_chart` | `history_page.rs:716-859` | 修复 V-11：按 `ChartSeries.unit` 与 `decimals` 动态测宽并渲染至 Tooltip 层；`Thermal` Tab 支持左 `°C` / 右 `W` 双 Y 轴 | `"时间 00:46"` + 各系列色点/名称/带单位精确数值 |

### 4.2 A/B 双场次对比布局（`history_page.rs` 新建子模块 `history_compare.rs`）

- **入口**：左侧历史列表每张会话卡片右下角悬停（或选中态）出现紧凑胶囊 **`对比`** / **`A`** / **`B`**；顶部选中报告 Header `CSV` 左侧增加 **`A/B 对比`** 开关按钮（未选第二场时点击提示「请从左侧列表点击另一场次的「设为 B」」）。
- **配色（区分色盲友好、浅/深色 WCAG 均 `>=4.5:1`）**：
  - 基准场次 **A**：沿用主蓝 `primary_accent`（浅 `#3482FF` / 深 `#3B8BFF`），实线 `2.0px`。
  - 对比场次 **B**：选用琥珀橙/洋红紫 `compare_b_accent`（推荐紫罗兰：浅 `#7C3AED` / 深 `#A78BFA`，与 A 蓝、好绿、警黄、危红均不撞色），虚线 `1.8px`（或实线半透明带不同点标记）。
- **布局结构（替换单场详情主体）**：
  1. **对比顶栏卡片**：左右对称 `[A 场次名 · 时长 · API]` ⇄ `[交换 A/B]` ⇄ `[B 场次名 · 时长 · API]` + 右侧 `退出对比`。
  2. **Δ 差值 KPI 行（6格等高）**：每格显示 `平均帧率` / `1% Low` / `0.1% Low` / `P95 帧时间` / `卡顿次数` / `平均功耗`，格式为 **`A 数值 vs B 数值`** + 底部带方向语义徽章 **`+14.2 (+16.3%)`**（FPS 高为绿、帧时间/卡顿/功耗低为绿）。
  3. **归一化双线叠加图（`height = 276px`）**：X 轴支持切换 **`相对时间 (秒)`** / **`进度百分比 (0%–100%)`**（默认百分比对齐不同时长场次）；共用十字准星同时显示 `A 值 | B 值 | Δ 差值`。
  4. **下方并排 2 卡等高**：左卡 **4区间帧时间分布双柱对比**（A 实心 / B 半透明斜纹）；右卡 **关键变化结论**（3～5 条自动算出的差异解读）。

### 4.3 4 区间帧时间分布直方图（`<8.3 / 8.3–16.7 / 16.7–33.3 / >33.3 ms`）

- **数据来源**：复用 `SessionSampleRow.frame_time_ms`（过滤 `!is_finite() || <= 0.0`），零样本时展示居中空态 `"暂无有效帧时间分布数据"`。
- **摆放位置**：
  - 单场历史报告中置于「性能曲线」卡片正下方、与「报告解读」**左/右并排或作为左栏上半部分**（推荐在 `报告解读` 卡片上方独立铺开宽 `100%` 的紧凑卡片 `height = 138px`，横排 4 根清晰粗柱或 1 条 `18px` 100% 堆叠总览条 + 下方 4 列带色标详情柱）。
  - 优先采用 **「顶部 100% 分段总览条（`12px` 高）+ 4 列等宽明细卡」**，视觉扫描最快、不占垂直空间（总高约 `118px`）。
- **4 区间语义色板（浅 / 深色双主题对比度均 `>= 4.5:1` 文字配软底）**：

| 区间 | 等效帧率 | 含义 | 浅色柱 / 文 / 软底 | 深色柱 / 文 / 软底 |
|---|---|---|---|---|
| `< 8.3 ms` | `> 120 FPS` | 极流畅 | `#0EA5E9` / `#0369A1` / `#E0F2FE` | `#38BDF8` / `#7DD3FC` / `#132B3D` |
| `8.3–16.7 ms` | `60–120 FPS` | 流畅 | `#16A360` / `#0E7A46` / `#E8F8EF` | `#34C77B` / `#52DA92` / `#163024` |
| `16.7–33.3 ms` | `30–60 FPS` | 偏慢 | `#DF8012` / `#9E5204` / `#FFF4E5` | `#F5A524` / `#FFB84D` / `#332614` |
| `> 33.3 ms` | `< 30 FPS` | 卡顿 | `#D9363E` / `#C2262E` / `#FDECEE` | `#E05259` / `#FF7B80` / `#381C1F` |

- **显示字段与交互**：每列展示 `[区间标题] · [等效 FPS] · [占比 %（mono 18px Bold）] · [样本数 N 帧]`；悬停任意分段或列高亮对应区间并弹出 Tooltip（`占比、采样点数、平均帧时间`），可后续联动在主曲线上高亮对应超阈值点。

### 4.4 Per-Game Profile 分游戏浮窗方案 UI

- **浮窗配置页（`overlay_page.rs` 顶部操作条左侧或第一行）**：
  - 在 `启用浮窗 / 锁定位置 / 防录屏` 之前增加紧凑下拉 **`方案：[ 全局默认 ▾ ]`**（列出「全局默认」及所有已有专属方案的游戏 EXE 名，如 `StarRail.exe · 专属`、`cs2.exe · 专属`）。
  - 旁配两个小胶囊：`+ 新建游戏方案`（弹窗或内联选择白名单游戏 EXE 复制当前配置）与当选中某游戏方案时出现的 `删除方案 / 重置为默认`；右上角主按钮文案联动显示 `保存方案` / `应用并保存`。
  - 选中某游戏专属方案时，顶部操作条边缘加 `1px primary_accent` 细指示与徽章 **`正在编辑专属方案：StarRail.exe`**, 防止误以为在改全局默认；**不影响 `preview_mode` 与 `OverlayPreviewState` 同步语义**。
- **游戏与进程页（`games_page.rs` 白名单行内联动）**：
  - 白名单每行在 `移除` 按钮左侧增加紧凑徽章按钮：无专属方案显示浅灰 **`默认`**（悬停变 `配置专属方案`），已有专属方案显示蓝软底 **`专属浮窗`**；点击直接切换到 `Tab::HudStudio` 并预选对应游戏的 Profile。

### 4.5 Alert 告警设置 UI（`settings_page.rs`「常规与外观」或独立 `settings_alerts.rs`）

- **摆放位置**：推荐在 `settings_page.rs`「常规与外观」页、`驱动与硬件采集优化` 卡片上方（**与右栏解耦的整宽双列卡片 `告警与基准录帧`**，高度紧凑约 `148px`；首屏滚一下即达，且不挤占浮窗页空间），并在 `overlay_page.rs`「阈值着色」旁加 `联动告警阈值 →` 跳转提示。
- **控件规格（2列对齐）**：
  - 左列（**阈值与触发**）：
    - 总开关：`启用超温/掉帧告警`（默认关或温和柔光开，与用户配置一致）；
    - `CPU/GPU 温度告警线`：复用 `overlay.colors.temp_warn_c` / `temp_crit_c` 滑块或显示只读摘要+快捷微调，**避免两处阈值失同步**；
    - `低帧率告警线`：滑块（`15～120 FPS`）+ `持续时间去抖` 分段（`2s / 5s / 10s`）。
  - 右列（**呈现方式与冷却**）：
    - 开关：`浮窗边缘柔光告警`（§2.5）；
    - 开关：`系统托盘通知提醒`（默认关，防全屏弹干扰）；
    - 开关：`告警提示音`（默认关，短轻柔滴声）；
    - 分段：`防打扰冷却`（`30s / 60s / 3m / 5m`）。
  - 底部右侧另设一键按钮 **`发送测试告警（浮窗柔光预览）`**，方便用户在桌面确认 `bg_opacity = 0.0` 下的效果。

### 4.6 一键诊断导出按钮 UI（`settings_page.rs`「系统自检」页）

- **摆放位置**：`系统自检` 子标签 → **`采集源与健康度` 卡片右上角**（`miuix_section_header` 同行 `right_to_left`），放主/次胶囊 **`导出诊断包`**（`ButtonTone::Tonal`，高 `26px`，宽 `98px`，配下载/文档线框矢量图标）+ 旁配状态文字（导出成功后显示短路径徽章与 `打开目录` 链接）。
- **内容与安全交互**：
  - Hover Tooltip 清晰说明包含内容：`脱敏配置、最近日志、传感器快照、ETW 丢包统计与硬件自检信息（不含个人隐私文件）`；
  - 默认直接导出到 `AppConfig::default_data_dir()/diagnostics/watchgame_diag_YYYYMMDD_HHMMSS.zip`（或 `.json`），后端必须复用 `wg-storage/src/export.rs::validate_export_output_path`（仅允许绝对路径、合规扩展名、禁止系统目录）；
  - 导出进行中按钮切为 `导出中…` 并禁用防连点；成功弹绿色 Toast + 卡片内显示文件名及字节数（`miuix_badge`），失败弹红色 Toast 并给出具体中文原因。

---

## 5. 重点诊断 C：架构约束与零回归保障

### 5.1 必须完整保留的 4 项 `2026-12-31` 已修复契约

| # | 契约 | 精确源码位置 | 不变量（改造禁止破坏） | 验证方法 |
|---|---|---|---|---|
| 1 | **`header_action_buttons` 共享测试入口** | `crates/wg-app/src/ui/mod.rs:520-561, 717-740` | 保持 `pub(crate) fn header_action_buttons(ui, p, is_elevated, locked, preview_on) -> (Option<HeaderAction>, HeaderButtonRects)` 签名、`HeaderAction` 3个变体及各自 `Rect` 填充；拆开「锁定」「预览」外框时仍保留 `right_to_left` 返回真实按钮 `rect` | `cargo test -p wg-app header_preview_and_elevate_buttons_respond_to_real_pointer_clicks` |
| 2 | **`OverlayPreviewState` 预览真值同步** | `crates/wg-app/src/ui/client.rs:280-311` | `OverlayConfig.preview_mode` 带 `#[serde(skip)]`，UI 必须以守护进程返回的 `IpcResponse::OverlayPreviewState { enabled }` 回写 `config.overlay.preview_mode` 并置 `config_dirty_sync = true`；失败时回滚为 `false` 并弹 Toast。新增 Per-Game Profile 切换时不得绕过该同步路径 | 单测/端到端隔离实例（`WATCHGAME_INSTANCE_SUFFIX='_e2e'`）测开启/失败回滚/关闭 |
| 3 | **`preview_mode` 透明保底（仅桌面窗）** | `crates/wg-overlay/src/controller.rs:524-531` | 桌面独立预览窗在 `self.config.preview_mode && self.config.bg_opacity < 0.6` 时临时用 `bg_opacity: 0.86, bg_blur: false` 保证肉眼可见，**且不写入用户配置**。**绝不得**把此保底搬进 `overlay_page.rs` 内嵌 Direct2D 舞台（嵌入舞台需忠实预览 `0%` 透明） | 桌面预览端到端核验 + `overlay_studio` `bg_opacity=0.0` 目测透明与 `Outline8` 描边 |
| 4 | **`OverlayScene` 差量缓存与 `SetWindowPos` 节流** | `crates/wg-overlay/src/controller.rs:543-620` | 静止帧 `self.last_scene.as_ref() == Some(&scene)` 时跳过 `render_scene` 与 `UpdateLayeredWindow`；`SetWindowPos` 置顶重断言保持 `>= 2s` 节流。新增 `pills`（`REC 24s`）与 `alert_glow` 必须实现 `PartialEq` 并仅在整秒/状态跳变时变动，严禁高频动画破坏缓存命中率 | 静态桌面 `20s` 帧间光栅化计数=1；`REC` 录帧下仅 `1Hz` 刷新 |

### 5.2 `ui/` 模块行数控制与拆分规划

当前 `crates/wg-app/src/ui/` 实际行数（`Get-Content` 实测，注：`mod.rs` 较 `2026-12-31` 验收的 395行已增长至 739行，`widgets.rs` 为 937行）：

| 文件 | 当前行数 | 目标上限 | 计划改动与拆分策略 |
|---|---:|---:|---|
| `mod.rs` | 739 | `<= 650` | 将 `ShotState` / `save_color_image_png` / `advance_shot` 等自动化截图逻辑抽至新建 `shot.rs`（~160行），保持 `mod.rs` 纯净只管导航与顶栏；`header_action_buttons` 保留原处 |
| `widgets.rs` | 937 | `<= 800` | **禁止继续膨胀**！新增 `miuix_text_edit` 前先把图标与 Toast（`miuix_brand_logo`/`miuix_theme_icon`/`miuix_anchor_dot`/`miuix_toast`/`miuix_warning_icon`，约170行）抽至 `icons_toast.rs`，使 `widgets.rs` 回落至 `~790` 行 |
| `overlay_page.rs` | 914 | `<= 700` | 抽离 `PreviewCache` + `draw_preview_backdrop` + `draw_overlay_scene_egui` 至 `overlay_preview.rs`（~260行），腾出空间容纳自适应高度、3列网格开关与 Per-Game Profile 选择器 |
| `overview.rs` | 903 | `<= 850` | 仅做高度对齐、标签清理与传参 `SparklineMeta`，净增 `< 40` 行（若超出900则将 `render_cpu/gpu/ram_summary_card` 抽入 `overview_cards.rs`） |
| `settings_page.rs` | 874 | `<= 750` | 将 `render_self_check` + 一键诊断导出按钮或 Alert 告警卡片抽至 `settings_alerts.rs`（新增）与/或复用 `settings_extra.rs`（当前仅277行，余裕极充足！） |
| `history_page.rs` | 859 | `<= 650` | **强制拆分**：新建 `history_charts.rs`（`draw_line_chart`、整刻度 `nice_ticks`、双 Y 轴、4区间帧时间直方图）与 `history_compare.rs`（A/B 双场次对比面板与 Δ KPI），避免单文件破千 |
| `client.rs` | 759 | `<= 850` | 仅新增 Per-Game Profile / Diagnostic Export / Alert Test 命令分发，净增 `~70` 行 |
| `games_page.rs` | 667 | `<= 780` | 补齐搜索框、行首字母图标、专属方案跳转徽章、脏状态指示与整行高 `ScrollArea` |
| `theme.rs` | 657 | `<= 700` | 新增 `ram_accent`/`disk_accent`/`frametime_accent`/`compare_b_accent` 与 4档帧时间直方图色板，同步扩展 WCAG AA 单元测试 |
| `charts.rs` | 416 | `<= 600` | 统一悬停十字准星与 Tooltip Helper，补齐 `draw_sparkline`/`draw_frametime_chart`/`draw_handle_chart`/`draw_core_bars` 交互 |
| `settings_extra.rs` | 277 | `<= 550` | 顺势承接 `render_alerts_card` 与 `NVML` 文案优化，最大化复用现有模块 |

---

## 6. 建议实施批次与验收标准

### 批次 1（P0 阻断修复 · 立即做）
1. **V-01 + V-02**：修复 `effective_font_size_delta` 与 `DWriteMeasurer` overhang 测宽 + `draw_text_with_edge` 描边外扩框；为 `bg_opacity < 0.25` 的 `CompactBar` 恢复双层 1px 分组细竖线。
   - 验收：`--selftest render-overlay` 全13+图零裁切；新增 `compact_transparent_dark.png`、`compact_transparent_snow.png`、`compact_transparent_neon.png`（`bg_opacity=0.0`）三张实拍并目测 `FPS`/`1%L`/`4120`/`1860`/`VRAM` 完整无缺。
2. **V-03 + V-05**：修复 `settings_page.rs` 按钮在 `ui.columns(2)` 中拉伸；落地 `miuix_text_edit` 解决 `04_game_lists.png` / `06_settings.png` 输入框首字裁切与隐形描边。
3. **V-04 + V-15**：`overlay_page.rs` 预览舞台按预设自适应高度、9宫格右侧并排显示器/文字边缘/毛玻璃、监控项改3列对齐网格。
   - 验收：`1239×798` 重拍 `03_overlay_studio.png`，左卡至文字边缘、右卡至阈值着色主体首屏完整可见。

### 批次 2（P1 视觉精修与核心新特性）
1. **浮窗**：V-06 常态温度退热、V-07 `VRAM` 单位与 `gpu_fan` `F` 前缀对齐、`REC 24s` 录帧徽章与柔光告警（§2.4 / §2.5，含 `compact_rec_alert_transparent_snow.png` 验证图）。
2. **主界面精修**：V-08 实时页底卡等高、V-09 `↓`/`↑` 空格与 `时间占比`/`ACPI 回退` 文案、V-10 顶栏双独立胶囊按钮（保留 `header_action_buttons` 测试）、V-16 进程表整数行高与禁用态对比度。
3. **新可视化与功能 UI**：
   - `history_charts.rs` 整刻度 + 双 Y 轴 + 带单位 Tooltip + 4区间帧时间直方图；
   - `charts.rs` 全图表十字准星与 Tooltip；
   - `history_compare.rs` A/B 双场次对比；
   - `overlay_page.rs` + `games_page.rs` Per-Game Profile 联动 UI；
   - `settings_extra.rs` 告警设置卡片 + `settings_page.rs` 一键诊断导出按钮。

### 批次 3（P2 细节抛光与卫生）
1. V-19～V-28 全部细节项（单位/小数一致、启动预热 Sparkline、搜索框、脏状态角标、保存按钮上移顶部条、`mod.rs`/`widgets.rs` 瘦身拆分、死变量清理）。
2. 全量门禁：`cargo clippy --workspace --all-targets -- -D warnings` 0 警告、`cargo test --workspace -- --test-threads=1` 全通过（含 `header_preview_and_elevate_buttons_respond_to_real_pointer_clicks` 与 `miuix_light_and_dark_palettes_meet_wcag_aa`），以及重新抓取 `docs/ui-preview/` 全部浅/深色 + 纯透明 HUD 实拍图复核。
