# FloatAsk Rust + WebView2

双击本目录的 `Start-FloatAsk-Rust.cmd`，也可以直接运行 `FloatAsk-WebView2-x64-native.exe`。这两个入口默认使用本目录的 `userdata`。通过外层工作区的同名启动器运行时，会继续使用工作区根目录的 `userdata`。可通过 `--data-dir <目录>` 指定其他数据目录。

Rust 进程负责托盘、悬浮球、框选、截图和 OCR。首次打开设置、结果、翻译、历史或字体窗口时启动 Windows 的 Microsoft Edge WebView2 Runtime。

首次配置和完整设置可填写 API 端点、模型 ID 和 API Key。Gemini 原生和 Google 的 OpenAI 兼容接口各有独立的服务选项。

| 服务 | API 端点示例 | 模型名 |
| --- | --- | --- |
| OpenAI 兼容 | `https://example.com/v1` 或完整的 `/v1/chat/completions` URL | 服务提供的模型 ID |
| Gemini API | `https://generativelanguage.googleapis.com/v1beta` 或完整的 `/models/模型:generateContent` URL | Google 或网关提供的模型 ID |
| Claude Messages | `https://api.anthropic.com/v1` 或完整的 `/v1/messages` URL | Anthropic 或网关提供的模型 ID |

修改端点或服务后，请使用该端点的 API Key。模型连接测试发送简短文本，不携带截图。Gemini 和 Claude 协议已使用本地模拟服务通过首次配置、连接测试、流式文本和图片请求验证。

## 从源码构建

在本目录运行以下命令。构建脚本默认使用本目录的 `ui` 资源。也可设置 `FLOATASK_UI_SOURCE` 指向带有对应设置控件的界面资源目录。

```powershell
cargo test --release --locked
cargo build --release --locked
```

构建产物位于 `target/release/floatask-webview.exe`。在本目录直接运行该文件时，可传入 `--data-dir userdata` 与本目录的便携启动器使用同一配置。

界面冒烟测试使用独立构建目录和临时配置目录。

```powershell
cargo build --release --locked --features ui-smoke --target-dir target/ui-smoke
python smoke.py target/ui-smoke/release/floatask-webview.exe
```

悬浮球支持拖放定位、主要操作、右键菜单和跟随系统浅色或深色。常用字体使用 Windows 回退字体。WebView2 版支持检查 GitHub Releases。自动下载安装、原版的贴边动画和混合 DPI 双屏拖选仍有待移植或验证。

悬浮条的框选、剪贴板和历史 SVG 提取自随附 Electron 原版的 `resources/app.asar`。构建时将原始 SVG 转换为不同 DPI 的位图蒙版，运行时按主题着色。更多、追加和翻译沿用原版的文字字符。

悬浮条使用 Win32 逐像素透明度绘制边缘和按钮圆角。仅显示悬浮条时仍由单个 Rust 进程运行。

Windows 通知区域使用随附原版的浮问图标。右键可框选、连续框选、截图翻译、解释剪贴板、打开历史或设置、切换悬浮球和退出。双击可直接框选。Explorer 重建任务栏后，浮问会重新注册托盘图标。

## 原生版性能实测

Windows 11 同机交替运行 Electron 原版和原生 Rust 版。首次设置和 OCR 各运行 5 次，其他桌面场景各运行 3 次，均取中位数。每轮使用独立数据目录，关闭更新和检索。桌面场景在目标窗口出现 4 秒后采样，托盘场景在启动 4 秒后采样。CPU 为采样时仍存在的进程树累计 CPU 时间，工作集之和可能重复计入共享页。

| 指标 | 原版 Electron | 原生 Rust + WebView2 |
| --- | ---: | ---: |
| 首次设置窗口出现 | 1,070.1 ms | 759.7 ms |
| 首次设置窗口私有内存 | 152.8 MiB | 120.6 MiB |
| 首次设置窗口工作集之和 | 473.7 MiB | 407.2 MiB |
| 首次设置窗口累计 CPU 时间 | 1,468.8 ms | 2,125.0 ms |
| 悬浮球窗口出现（圆角修复后复测） | 553.5 ms | 113.1 ms |
| 悬浮球私有内存（圆角修复后复测） | 110.8 MiB | 2.5 MiB |
| 悬浮球累计 CPU 时间（圆角修复后复测） | 1,218.8 ms | 46.9 ms |
| 热键到框选窗口出现 | 139.3 ms | 15.6 ms |
| 框选时私有内存 | 152.3 MiB | 3.4 MiB |
| 松开鼠标到截图结果窗口出现 | 1,179.6 ms | 613.2 ms |
| 截图结果窗口私有内存 | 231.0 MiB | 118.0 MiB |
| 截图结果窗口累计 CPU 时间 | 2,812.5 ms | 1,906.2 ms |
| 仅托盘私有内存 | 94.6 MiB | 2.4 MiB |
| 关闭设置后的私有内存 | 112.3 MiB | 5.1 MiB |
| 1000 × 300 PNG 的 OCR 请求 | 513.2 ms | 56.4 ms |

这轮测试所用的 EXE 为 6.51 MiB，WebView2 运行时由系统提供。OCR 测试比较原版 PowerShell 与预热后的 Rust 工作进程，计时包括图片读取和文字输出。截图结果计时以窗口可见为止。端到端冒烟测试使用本地模拟的 Gemini 和 Claude，覆盖真实框选输入、截图、模型图片请求、流式回复和窗口透明边缘。首次设置仍是 CPU 开销高于原版的场景，远程模型和混合 DPI 双屏未纳入这些性能数据。

设置页的额外 CPU 开销主要来自 WebView2 浏览器主进程。渲染进程抽样约 344–391 ms，WebView2 浏览器主进程约 1,062–1,203 ms。

性能脚本与原版对照程序位于外层工作区。下列性能命令从外层工作区根目录运行，默认测试本目录随附的 EXE。要测试自行构建的 EXE，可加上 `-WebViewExe .\FloatAsk-Rust\target\release\floatask-webview.exe`。

```powershell
.\original-ui\benchmark.ps1 -CompareWebView -Runs 5 -IdleSeconds 4
.\original-ui\benchmark.ps1 -CompareWebView -BubbleOnly -Runs 3 -IdleSeconds 4
.\original-ui\benchmark.ps1 -CompareWebView -Selection -Runs 3 -IdleSeconds 4
.\original-ui\benchmark.ps1 -CompareWebView -Result -Runs 3 -IdleSeconds 4
.\original-ui\benchmark.ps1 -CompareWebView -TrayOnly -Runs 3 -IdleSeconds 4
.\original-ui\benchmark.ps1 -CompareWebView -AfterSettingsClose -Runs 3 -IdleSeconds 4
cargo build --release --locked
.\original-ui\benchmark.ps1 -OcrOnly -OcrWorker target/release/floatask.exe -Runs 5
```

## 早期 WebView2 版实测

### 与 Electron 版的性能对比

同一台 Windows 机器，每组 5 次取中位数。每次使用新数据目录，开启悬浮球和首次设置，关闭检索和自动更新。启动时间从启动应用进程到设置窗可见。内存在 4 秒后采样，包含各自的子进程。Electron 已解包，WebView2 Runtime 已安装。

| 指标 | 原版 Electron | Electron + Rust 工作进程 | Rust + WebView2（白边修复版） |
| --- | ---: | ---: | ---: |
| 设置窗出现 | 1,190 ms | 1,103 ms | 1,136 ms |
| 进程树私有内存 | 157.6 MiB | 147.7 MiB | 310.6 MiB |
| 进程树工作集之和 | 476.2 MiB | 448.9 MiB | 495.0 MiB |
| 进程数 | 5 | 6 | 8 |

上一版单文件 Electron + Rust 发行包为 160.45 MiB，WebView2 EXE 为 14.27 MiB。WebView2 运行时由系统提供。测试场景未包含截图、OCR 或远程模型延迟。

```powershell
.\original-ui\benchmark.ps1 -CompareWebView -Runs 5 -IdleSeconds 4
```

### 低内存版复测

低内存版关闭 WebView2 的 GPU 加速，隐藏页面使用低内存级别，重新显示时恢复常规级别。它还关闭了透明窗口的 Windows 外框线。悬浮球和结果窗的四侧外沿都通过了像素检查。

同机各运行 3 次，设置窗可见 4 秒后采样，取中位数：

| 指标 | Electron + Rust | WebView2 优化前 | WebView2 低内存版 |
| --- | ---: | ---: | ---: |
| 设置窗出现 | 945 ms | 710 ms | 911 ms |
| 进程树私有内存 | 147.6 MiB | 286.9 MiB | 197.4 MiB |
| 进程树工作集之和 | 444.2 MiB | 488.8 MiB | 513.6 MiB |

```powershell
.\original-ui\benchmark.ps1 -CompareWebViewMemory -Runs 3 -IdleSeconds 4
```

### 全面优化后的结果

优化版增加了按需启动 WebView2。关闭悬浮球时只保留 Rust 托盘进程，实测私有内存约 2.3 MiB。打开悬浮球后 WebView2 才启动。设置页关闭后，隐藏页切换到低内存目标级别。OCR 预处理改用灰度单通道图像，减少中间缓冲。历史列表只序列化摘要。

当前版的 3 次中位数如下：

| 场景 | WebView2 优化版私有内存 | WebView2 优化版工作集 |
| --- | ---: | ---: |
| 仅托盘 | **2.3 MiB** | **15.8 MiB** |
| 悬浮球 | 123.6 MiB | 326.1 MiB |
| 设置关闭后 | 132.5 MiB | 305.2 MiB |

仅托盘场景将 WebView2 常驻内存释放，关闭悬浮球不会影响全局热键和托盘菜单。打开框选、设置或结果窗口时按需创建 WebView2 页面。

### 启动与截图问答复测

首次设置优先显示，OCR 语言和插件清单按需读取。截图等待桌面合成器完成刷新，视觉附件只编码一次。问答和检索复用各自的 HTTP 连接，流式文字按 16 ms 合并发送给界面。历史列表只序列化摘要字段，翻译检索拥有独立请求状态。

同机各运行 3 次，交替顺序，设置窗可见 4 秒后采样，取中位数：

| 指标 | Electron + Rust | 上一版 WebView2 低内存版 | 当前优化版 |
| --- | ---: | ---: | ---: |
| 设置窗出现 | 997 ms | 1,122 ms | 837 ms |
| 进程树私有内存 | 146.6 MiB | 198.3 MiB | 196.0 MiB |
| 进程树工作集之和 | 435.9 MiB | 524.9 MiB | 518.1 MiB |

9 项 Rust 测试和 WebView2 冒烟测试通过，包含截图、OCR、Claude 流式图片请求、Gemini 连接测试及透明外框检查。此表未测试云端响应时间或长时间常驻内存。

```powershell
.\original-ui\benchmark.ps1 -CompareWebViewMemory -WebViewBaseline FloatAsk-WebView2-x64-lowmem.exe -Runs 3 -IdleSeconds 4
```
