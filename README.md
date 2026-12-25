# LiveSub (`v0.5.1`)

面向家庭影音的 **零云端强制成本双语字幕方案**：由 **Windows 算力节点（Rust）** 与 **Android TV 通用客户端（Kotlin）** 组成，通过轻量局域网协议 `SubNode v1`（UDP `18768` 自动发现 + HTTP `18769` `/v1/*`）解耦协同，支持两端错开版本混用。

---

## 核心特性

### 1. 三层字幕获取漏斗
- **L1 内嵌官方中字秒提**：探测到 MKV/MP4 内含完整非 Forced 官方中文字幕轨时直接无损抽出，零 AI 耗时；外语快翻通道自动跳过中文轨，并优先匹配完整英文对白轨。
- **L2 在线现成中字一键搜下**：内置免 Key 字幕源（并支持可选配置 Assrt Token），自动清洗片名/提取季集号、优先排序简英双语与同集匹配；下载后统一标准化为 UTF-8 BOM `.zh.srt`（兼容 UTF-16 / GB18030 / `.ass` / `.ssa` / `.vtt`）。
- **L3 本地 / API AI 啃生肉兜底**：仅在前两层无结果时启动 AI 流水线（内嵌外语轨走快翻，纯无字生肉走 ASR + 上下文批翻）。

### 2. ASR 与翻译润色双自由选择器
- **本地 ASR 模型目录**：根据本机硬件分级推荐且不锁死选择，支持内置 `Qwen3-ASR 1.7B (Vulkan)` 与多款 `Whisper.cpp` 量化模型一键下载（含 `whisper-cli.exe` 自动安装与镜像回退）。
- **云端 ASR API（可选）**：支持 Groq / SiliconFlow / OpenAI 等 Whisper 兼容接口，8 分钟音频自动切片与测速。
- **本地 LLM 与翻译 API**：支持 Ollama 本地模型（`gemma4:e2b`、`gemma4:e4b`、`qwen2.5:7b`、`qwen3:8b`、`gemma4:26b`）与 OpenAI 兼容翻译 API（DeepSeek / Qwen / Gemini / 智谱 GLM / SiliconFlow / ModelScope / Kimi / 本机 `llama.cpp` / 自定义），一键热切。

### 3. 4GB 核显友好与电视观影排版
- **严格串行显存接力**：`Qwen3-ASR` 听写完成后显式 `drop()` 释放显存再唤醒 Ollama；`Whisper.cpp` 以独立子进程运行，退出即归零显存。
- **电视单行短句断句节奏**：工作台提供 `紧凑短句` / `标准影视` / `宽松长句` 三档切换，结合 Silero VAD、Whisper `-ml/-sow` 词边界限长与 `sub-core::split_long_subtitles` 智能拆句，告别多行糊屏。
- **德语/多语种防漏翻护栏**：强化批量与单句 Prompt，自动检测原样照搬或大段残留外语并触发强约束单句重翻（放行专有名词）。
- **LAN SMB 自动回写 & TV 体验**：PC 端支持将 `.zh.srt` 通过 SMB 直接写回电视/NAS 原视频盘；Android TV 端支持防重复索引、后台批量队列、内置 HTTP Range 直读（`>180MB` 必弹窗确认，不静默执行）及自动/手动双播放模式。

---

## 安全与隐私设计
- **API Key / Token 加密**：全部敏感密钥仅经 **Windows DPAPI** 加密保存于 `%LOCALAPPDATA%\LiveSub\node_config.json`，HTTP 接口仅回传掩码，绝不明文落盘或写日志。
- **SMB 密码不落盘**：仅在当次连接时通过隐藏 `net use` 传递，绝不写入配置文件。
- **网络与边界防护**：
  - 本机管理、模型管理、配置读写、文件选择与退出接口均强制限制 `is_loopback`。
  - 移除通配符 `Access-Control-Allow-Origin: *`，拦截跨站 `Origin` CSRF `POST` 请求，统一附加 `X-Content-Type-Options: nosniff`、`X-Frame-Options: DENY`、`Referrer-Policy: no-referrer` 与 `Cache-Control: no-store`。
  - 在线字幕下载与版本更新检查严格限制公网 `https://` URL（防 SSRF / `javascript:` 注入）；LAN 直读与 SMB 回写仅允许私网/回环/链路本地 IPv4。

---

## 快速构建

### 1. 运行测试 & 构建 Windows 算力节点 (`livesub-node`)
要求：Rust toolchain、`ffmpeg` / `ffprobe` 在 `PATH` 中（如需本地 Ollama，安装 Ollama 即可；如需本地 `Qwen3-ASR 1.7B`，请将运行库 DLL 与 `silero_vad.onnx` 放在程序同级 `runtime\` 或 `%LOCALAPPDATA%\LiveSub\runtime\`，或通过环境变量指定）。

```powershell
cargo test --workspace
cargo build --release -p livesub-node
```

### 2. 构建 Android TV 客户端 (`apps/android`)
要求：JDK 17、Android SDK (`compileSdk 34`, `targetSdk 29`)、Gradle 8.9。

```powershell
cd apps\android
gradle :app:testDebugUnitTest :app:assembleDebug
```

---

## 常用环境变量（可选）
- `LIVESUB_QWEN3_DIR`：自定义 `Qwen3-ASR-1.7B` 模型目录
- `LIVESUB_LLAMA_CPP_DIR`：自定义 `llama.dll` / `ggml.dll` 所在目录
- `LIVESUB_ORT_DLL`：自定义 `onnxruntime.dll` 路径
- `LIVESUB_SILERO_VAD`：自定义 `silero_vad.onnx` 路径

## License
[MIT](./LICENSE)
