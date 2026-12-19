# CutTool v3.0

CutTool v3.0 是一款面向 Windows 11 的**纯 Rust 原生**极速截图、高精度 OCR 与混合流式翻译工具。相比旧版 C# WinForms（已归档至 Git 标签 [`v2.0.5`](../../tags/v2.0.5)），v3.0 采用**三进程按需隔离架构**与 **Direct2D / Windows 11 Acrylic 毛玻璃 UI**，将常驻空闲内存压至 Windows 物理下限（约 1.5–3 MB），空闲时 0 MB GPU / AI 内存占用。

---

## 核心特性

### 1. 极致低内存：三进程按需架构
| 进程 | 职责 | 生命周期 | 内存与资源占用 |
|---|---|---|---|
| `cuttool.exe` | 纯 Win32 托盘、全局快捷键、单实例与子进程调度 | 常驻后台 | 零 D3D11 / Direct2D / ONNX / WebView2 依赖，空闲约 **1.5–3 MB** |
| `cuttool-ui.exe` | 165Hz Direct2D 截图选区、放大镜、屏幕贴图、毛玻璃结果卡与设置窗口 | 按需启动，窗口关闭即退出 | 关闭后 100% 释放 GPU / D2D 驱动内存（空闲 **0 MB**） |
| `cuttool-ai.exe` | PP-OCRv5 ONNX 推理、流式翻译、SQLite 缓存、模型下载与本地 GGUF 托管 | 按需启动，空闲超时自动退出（默认 `45s`，可设为 `0s`） | 退出后 100% 释放 RAM 与显存（空闲 **0 MB**） |

### 2. 165Hz Direct2D 暗黑毛玻璃 UI（Dark Frosted Glass）
- **PerMonitorV2 高清原生采集**：基于 DXGI Desktop Duplication（异常/虚拟屏自动无缝回退 Win32 `BitBlt`），在 2.5K/4K 150%+ DPI 下零模糊、无坐标偏移。
- **DWM 智能窗口吸附**：自动过滤隐藏/最小化/Cloaked 窗口并精确排除 Win11 阴影边框，鼠标悬停高亮、单击即选中。
- **像素级放大镜与取色器**：11×11 GPU 最近邻放大镜，按 `C` 键一键复制 `#RRGGBB` 色值。
- **Raycast / CleanShot X 风格悬浮工具栏**：内置复制、贴图、OCR 识别、翻译、保存、另存为、重新框选、取消；复制同时写入 `PNG`、`CF_DIB`、`CF_BITMAP` 与 `CF_HDROP`（支持在文件资源管理器直接 `Ctrl+V` 粘贴为 PNG 文件）。
- **屏幕贴图（Pin）**：无边框置顶 Direct2D 窗口，支持滚轮指针锚点缩放（25%–400%）、`Ctrl+滚轮` 调透明度（20%–100%）、双击/`Esc` 关闭，以及贴图与原位译图一键切换。

### 3. 毫秒级高精度 OCR + 一键 VLM 精修
- **PP-OCRv5 Mobile（默认 CPU）**：多语言（中/英/日/代码/符号）高精度识别，约 21.5 MB 模型包，自动 2× Lanczos3 小字超分与留白预处理，多核 CPU 毫秒级响应。
- **PP-OCRv5 Server（GPU DirectML）**：高密度 CJK、复杂代码与超小 UI 字体最高本地精度。
- **Windows WinRT OCR 兜底**：零下载离线备用模式。
- **一键 AI 精修（VLM Escalation）**：遇到手写体、数学公式或复杂表格，可在结果卡片一键升级至 OpenAI 兼容视觉大模型。

### 4. 混合流式翻译 + 原位译图 + 本地 GPU 离线模式
- **SQLite 毫秒级本地缓存**：重复文本 `<1 ms` 命中。
- **6 个内置云端流式预设（独立代理策略）**：
  - `Qwen-MT`（阿里云 DashScope `qwen-mt-flash`，默认直连）
  - `DeepSeek`（`deepseek-chat`，默认直连）
  - `Google Gemini`（`gemini-2.5-flash-lite`，默认系统代理）
  - `DeepL`（Free / Pro API，默认系统代理）
  - `腾讯翻译君 TMT v3`（TC3-HMAC-SHA256 签名，默认直连）
  - `自定义 OpenAI 兼容接口`
- **本地 GPU 离线翻译（可选）**：支持在设置窗口一键下载 **Tencent HY-MT1.5-1.8B（Q4_K_M GGUF）** 与预编译 Vulkan `llama-server`，按需在 NVIDIA RTX 等 Vulkan GPU 上离线流式翻译，空闲自动退出归还全部显存。
- **双语浮动卡片 & ClearType 原位译图**：支持流式逐字输出、原文可编辑后无重识别重试、语言对快速切换，以及基于外边框中值取色与 WCAG 对比度自适应的 **ClearType 原位译图**。

### 5. 零 C 盘占用便携架构 & 无缝 v2 → v3 迁移
- **纯 D 盘自包含目录（默认 `D:\CutTool`）**：程序本体、配置文件（`data\settings.json`）、本地 AI 模型（`data\models\`）、Vulkan `llama-server` 运行时（`data\runtime\llama\`）、SQLite 翻译缓存（`data\cache\`）与剪贴板临时图（`data\temp\Clipboard\`）全部收纳在安装目录下，支持环境变量 `CUTTOOL_HOME` 自定义，默认不在 C 盘写入文件或创建快捷方式。
- **自动迁移**：安装脚本会自动把旧版 C 盘配置与模型无损迁入 `D:\CutTool\data\` 并清理 C 盘残留；首次启动时自动保留快捷键、保存目录、导出格式、翻译语言方向等 v2 配置，并生成一次性备份 `settings.v2.bak.json`。

---

## 实测指标（Windows 11 2560×1600 @ 150% DPI）

> 以下数据均由本机 Release 产物（`cargo test --workspace` **97/97 全部通过，0 警告**）实测获得。

| 指标 | CutTool v2.0.5 (C#) | CutTool v3.0.0 (Rust) |
|---|---|---|
| 空闲常驻内存（Working Set / Private WS / Private Commit） | `46.54 MB` | **托盘实机常驻 `0.38–1.21 MB` WS**（`--memory-probe` `0.06–0.48 MB` WS / `1.43–1.73 MB` Private Commit，降幅 **97.4%–99.9%**，零 GPU/AI/WebView2 DLL） |
| Release 二进制体积 | `10.77 MB`（含 Tesseract） | `cuttool.exe` **`0.36 MiB`** · `cuttool-ui.exe` **`2.29 MiB`** · `cuttool-ai.exe` **`27.23 MiB`** + `DirectML.dll` `17.67 MiB`（共 `47.56 MiB`） |
| PP-OCRv5 Mobile 推理耗时（920×480 密集 11 框中英代码混排） | `1500–4000+ ms` | 冷启动 **`720 ms`** / 热调用 **`545–562 ms`**（`11/11` 框检出，平均置信度 `0.9711`） |
| 翻译/识别窗口关闭或空闲后 GPU 与 AI 内存 | 常驻 CLR 堆 | **`0 MB`**（`cuttool-ui` 与 `cuttool-ai` 自动退出，100% 归还 RAM/VRAM） |

---

## 工作区结构

```text
crates/
├── cuttool-common     # 配置与 v2 迁移、Named Pipe IPC 协议、路径、热键、模型清单、暗黑毛玻璃主题令牌
├── cuttool-tray       # cuttool.exe：纯 Win32 超轻量托盘常驻守护进程
├── cuttool-ocr        # PP-OCRv5 ONNX (ort + DirectML/CPU)、WinRT 兜底与 VLM 精修
├── cuttool-translate  # SQLite 缓存、6 大云端流式翻译、HY-MT1.5-1.8B Vulkan 本地翻译
├── cuttool-ai         # cuttool-ai.exe：按需启动、空闲自动退出的 AI 后台工作进程
├── cuttool-capture    # PerMonitorV2 DXGI 截屏、165Hz Direct2D 选区/放大镜/工具栏、剪贴板、屏幕贴图
├── cuttool-panels     # Win11 Acrylic 毛玻璃双语结果卡、ClearType 原位译图、5 标签设置窗口
└── cuttool-ui         # cuttool-ui.exe：按需启动的 UI 宿主进程
scripts/
├── build.ps1          # Release 构建并打包至 dist/
├── install.ps1        # 停止旧进程、部署至 D:\CutTool（便携自包含，默认不写 C 盘快捷方式）并自动迁移配置与模型
└── uninstall.ps1      # 停止进程并卸载（可选 -PurgeData 清除全部配置与模型）
```

---

## 环境要求

- **运行环境**：Windows 11 x64（推荐 22H2+ 以获得完整 Acrylic 毛玻璃与圆角体验；兼容 Windows 10 x64）。
- **构建环境**：
  - Rust 工具链 `1.92+`（`x86_64-pc-windows-msvc`）
  - Visual Studio 2022 C++ Build Tools（`MSVC v143 x64` + `Windows 11 SDK`）

---

## 构建、测试与安装

### 构建 Release 并打包到 `dist/`
```powershell
.\scripts\build.ps1
# 如需先清理 Cargo 缓存：
.\scripts\build.ps1 -Clean
```

### 运行全部单元测试
```powershell
cargo test --workspace
```

### 本地安装（默认部署到 `D:\CutTool`，零 C 盘占用）
```powershell
.\scripts\install.ps1
# 自定义安装目录：
.\scripts\install.ps1 -InstallDir "E:\Tools\CutTool"
# 若 dist/ 已构建好，跳过重新编译：
.\scripts\install.ps1 -NoBuild
# 仅安装不自动启动：
.\scripts\install.ps1 -NoLaunch
```

安装脚本会：
- 自动停止运行中的旧版或 v3 CutTool 进程
- 部署至 `D:\CutTool`（或 `-InstallDir` 指定路径），全部配置、模型与缓存收纳在 `<InstallDir>\data\`
- 自动把旧版 C 盘配置与模型无损迁入 `data\` 并清理 C 盘残留目录与快捷方式
- 默认不在 C 盘创建开始菜单或桌面快捷方式（如需创建可显式加 `-CreateStartMenuShortcut` / `-CreateDesktopShortcut`）

### 卸载
```powershell
# 卸载程序，保留个人设置与本地模型：
.\scripts\uninstall.ps1

# 卸载并彻底清除配置、模型与缓存：
.\scripts\uninstall.ps1 -PurgeData
```

---

## 历史版本

旧版 C# WinForms 实现（CutTool Native 2.0.5）完整归档于 Git 标签 `v2.0.5`：

```powershell
git checkout v2.0.5
```

## 许可证

[MIT](LICENSE)
