# LiveSub (`live-sub-rs`) 状态记录

更新时间：2026-12-27
状态：**TV `v0.6.1-demo` & PC `v0.5.4` 完成（已部署桌面）：TV 升级严格三段式解耦漏斗（探测内嵌中字 → 搜网上下载 → AI 听写）**

## 重要约定
- **开源安全审计与建仓准备（2026-12-26）**：已完成安全审计修复（移除 `check_for_update` PowerShell 拼接改纯 WinHTTP + `validate_public_https_url`、收紧 CORS 去除通配符 `*`、拦截跨站 `Origin` CSRF `POST`、补齐 8 处 `is_loopback` 校验、附加 `nosniff`/`DENY`/`no-referrer`/`no-store` 安全响应头、全仓脱敏个人路径与真实 IP、补齐 `LICENSE` / `.gitignore` / `README.md`），全仓正则扫描 `CLEAN_ZERO_HITS`，隔离端口验证通过并已更新桌面 `LiveSubNode.exe`。
- **零重复下载**：已有 `LocalVoicePC` Qwen3-1.7B / Vulkan 运行库 / `silero_vad.onnx` 只读复用；路线 A 新增轻量模型已存于 `%LOCALAPPDATA%\LiveSub\models\`（共 ~183 MB，含 `download_route_a_models.ps1`）。

## 已完成里程碑

### Phase 0：Workspace 骨架与跨平台构建守卫
- Android NDK 验证通过：`cargo ndk -t arm64-v8a build -p sub-ffi`（`NDK_EXIT=0`，1.57s）

### Phase 1：Windows 端（v1.0 — 路线 A 真流式 + 双引擎可热切 + 双行滚动 OBS）
1. **路线 A（默认，全本地、0 显存、0 网络）**：
   - **真流式 ASR**：`crates/sub-asr/src/sherpa_streaming.rs`（`sherpa-onnx` 2.0.4 Online Zipformer-EN int8, 69 MB, CPU）。加载前预锁本地 `onnxruntime.dll 1.28.2`，避免误撞 `System32` 旧版 `1.17.1`。
   - **纯 Rust 离线翻译**：`crates/sub-asr/src/opus_mt.rs`（`Xenova/opus-mt-en-zh` ONNX quantized + KV-Cache, 114 MB, CPU, 自研 Unigram Viterbi 分词）。
   - **真流式管道**：WASAPI 音频直喂流式解码，每 `160ms` 局部新词即触发离线译文更新，实现中英同步逐词生长。
2. **双行滚动 UI（桌面悬浮窗 `188px` + OBS 浏览器源 `http://127.0.0.1:18765/obs`）**：
   - 第 1 行柔和保留上一句定稿译文；第 2 行高亮显示当前实时生长译文 + 英文原文（OBS 支持 `?lines=1|2`、`?mode=`、`?size=`、`?bg=`、`?hide=`）。
3. **右键菜单热切引擎（保留 Qwen3-1.7B 对比）**：
   - 识别：`流式 Zipformer-EN (0显存)` ↔ `Qwen3-1.7B (Vulkan高精)`
   - 翻译：`本地 Opus-MT 离线极速 (0显存)` ↔ `在线极速翻译` ↔ `Ollama (CPU)` ↔ `仅原文`
4. **验证结果**：
   - 单元测试：**25/25 通过**（含 `opus_mt_translates_english_locally_when_model_present`、`normalizes_all_caps_streaming_english`、`obs_server_serves_html_and_live_json`、`gdiplus_renders_visible_argb_pixels`）。
   - 路线 A `--test-wav` 实测：`Zipformer` 加载 `2766ms`、`Opus-MT` 加载 **`656ms`**、实时词级翻译 **`84–267ms`**（0 显存、0 网络）。
   - 已知权衡：68 MB 流式 Zipformer (2023) 的英文准确率明显低于 Qwen3-1.7B（如 `"real-time subtitle"` 误听为 `"rio time suppled"`）。
5. **路线 A 实测结论与淘汰原因（挂起前复盘）**：
   - 同段 CS2 Vlog 实测对比显示，`Zipformer-EN 68MB` 在欧洲口音/户外噪音下 WER 极高，且为纯单语模型，无法应对影视剧英西混说等多语种切换场景（违背初衷）。
   - `Opus-MT en→zh` 面对短片段易复读（如 `See`→`见见`、`Think`→`思考思考`），且逐词重翻受英汉倒装影响视觉抖动严重、仅支持单语向。
   - 硬件实测边界：4GB AMD 核显（Radeon 680M）无法兼顾纯本地双开“多语种大 ASR + 多语种 LLM 翻译”与超低延迟。

## 已完成里程碑（续）

### Phase A：通用 `SubNode v1` 协议 + Windows 免费算力节点 + Android TV Demo
1. **协议与探针（`crates/sub-sync/src/subnode.rs`）**：
   - 统一协议 `subnode/1`，预留 `node_kind: pc | phone | cloud` 扩展位。
   - UDP 探针端口 `18768`（双向 `discover` / `beacon` 自动发现，免输 IP），HTTP 服务端口 `18769`。
2. **Core / ASR / Translate 离线追剧增强**：
   - `crates/sub-core/src/srt.rs`：新增 `parse_srt`（兼容 BOM/CRLF/HTML/ASS 标签）与 `export_srt_utf8_bom`（防 TV 播放器乱码）。
   - `crates/sub-asr/src/silero_vad.rs`：新增 `segment_pcm_with_timestamps`（自然停顿切完整长句，推荐 `max_segment_ms=10000, min_silence_ms=420`）。
   - `crates/sub-asr/src/qwen3_engine.rs`：放宽离线长句解码上限（`n_ctx=768`, `budget<=180`），补全 `es/fr/de/ru/it/pt` 语种规范化。
   - `crates/sub-translate/src/winhttp_client.rs`：`127.0.0.1`/`localhost` 强制 `WINHTTP_ACCESS_TYPE_NO_PROXY`，彻底隔离代理软件对本地 Ollama 的劫持。
   - `crates/sub-translate/src/batch_llm.rs`：新增 `OllamaBatchTranslator`（`gemma4:e2b`, `think: false`, 8 条批翻 + 前 3 条双语上下文 + 缺号单条补翻）。
3. **Windows 算力节点（`apps/node-windows` → 桌面 `LiveSubNode.exe`）**：
   - **无黑框原生桌面应用（2026-12-25）**：启用 `#![windows_subsystem = "windows"]`、单实例检测、系统托盘图标（`Shell_NotifyIconW`，支持左键唤起/右键菜单复制局域网地址与退出）与独立无地址栏 Edge/Chrome `--app=` 工作台窗口（隔离 profile，零额外浏览器干扰）；内嵌原生 Win32 文件选择框（`GetOpenFileNameW`）与图 2 多尺寸 `.ico`（16~256px）。
   - **Apple + Google 风格工作台（`assets/index.html`）**：双主题（Gallery Light / Obsidian Dark / 跟随系统）、严格 3 档字号与 `tabular-nums`、拖拽投递区、`Ctrl+K` 快捷命令面板、Sonner 风格 Toast、`POST /v1/refresh` / `POST /v1/pick-file` / `POST /v1/shutdown`。
   - **局域网直读接口（`POST /v1/jobs/from-url`）**：仅放行私网/回环/链路本地 IPv4 `http://`（防 SSRF），`ffprobe`（`-rw_timeout`）与 `ffmpeg`（`-rw_timeout` + `-reconnect*`）直接按 HTTP Range 跳读电视端大片的内嵌软字幕或音轨。
   - **内嵌字幕轨智能优选与条数校验（2026-12-26 修复 `media.rs`）**：读取片长、`disposition` 与 `NUMBER_OF_FRAMES*`，跳过 Forced/Signs/Songs/Commentary 强制轨，**优先匹配完整英文对白轨，再匹配其他外语全量轨**（非 SDH 优先），且 15 分钟以上长片字幕 `<80` 条自动跳过试下一轨或回退 Qwen3-ASR 完整听写；`cargo test -p livesub-node` 4/4 通过，`release` 已嵌入图标并部署至桌面 `LiveSubNode.exe`。
   - **电脑端 LAN SMB 自动回写原视频盘（2026-12-26 新增 `smb.rs`）**：新增 `GET/POST /v1/smb/config`、`POST /v1/smb/test`（仅限回环）与 `POST /v1/smb/writeback`（私网 IP 校验、拒 `..` 穿越、验证原视频 `.is_file()` 后写入 `<stem>.zh.srt`、400ms TCP-445 预探测、绝不落盘密码）；自动兼容 `\\电视IP\Share\<磁盘标签>\...` 一级目录匹配与自定义 UNC/映射盘路径；工作台内联 SMB 开关、路径、一次性密码连接与测试反馈；`cargo test -p livesub-node` **7/7 通过**，已嵌入图 2 图标部署至桌面 `LiveSubNode.exe`（`1,909,248` 字节）并后台重启。
   - **PC 端 `v0.4.0` 升级（2026-12-26）**：
     - **时间轴校准与重复翻译消除**：`media.rs` 注入 `-af aresample=async=1:first_pts=0` 锁定 PTS 消除长片漂移；`silero_vad.rs` 分离 pre-roll 与真实语音开口锚点（50ms 视觉提前）并取消强制切段 64ms 重叠；`sub-core::calibrate_subtitles` 合并相邻重复、补齐过短闪字并强制消除时间重叠（30ms 保护间隔）；`sub-translate` 增强防重复/防上下文泄漏检测（触发自动单句重翻）与 `[编号]`/`=>` 前缀剥离。
     - **硬件探针 + 本地模型下载选择器（`models.rs`）**：自动探测 CPU/核心/内存/GPU/显存/Vulkan/Ollama 并给出 3 档智能推荐（用户自由选择）；支持 `ollama pull` 实时进度下载、设为默认、删除与未装时 `winget` 一键安装 Ollama；自动合并本机已有模型。
     - **同源 API 服务商目录 + DPAPI 加密（`OpenAiBatchTranslator`）**：对齐 `local-voice-pc` 预设（DeepSeek / Qwen / Gemini / 智谱 GLM / SiliconFlow / ModelScope / Kimi / 本机 llama.cpp / 自定义 OpenAI 兼容），密钥仅通过 Windows DPAPI 加密落盘（HTTP 仅回传掩码），支持一键切换 `本地 Ollama` / `API 翻译` 与延迟测速。
     - **版本更新检查**：顶部新增 `v0.4.0 · 检查更新` 弹窗与 `GET /v1/version`、`POST /v1/update/check`（支持语义化版本比较与可选 HTTPS 更新源）。
     - **工作台 UI**：升级为 macOS 风格三页签（`工作台` | `本地模型` | `API 接口`），保持无 em-dash、`>=13px`、无 `transition: all`。
   - 严格两棒接力防 4GB 核显死机：`Qwen3-ASR-1.7B Vulkan` 听写 → 显式 `drop()` 释放显存 → 自动拉起 `Ollama gemma4:e2b` 批翻 → `keep_alive: 0` 卸载。
   - 实测快通道：英+西混说 5 条 SRT（含冷启动 Ollama）**15.0s** 完成；全通道音频 **25.4s**；**`POST /v1/jobs/from-url` HTTP Range 直读实测 16.8s 完成**（返回 UTF-8 BOM 双语 `.zh.srt`）。
4. **通用 Android TV Demo（`apps/android` → 桌面 `LiveSubTV-demo.apk`）**：
   - **全端换装图 2 图标**：多分辨率 `mipmap-{mdpi..xxxhdpi}` 圆角/圆形图标 + `drawable-xhdpi/tv_banner.png`（640×360 深炭黑横幅）。
   - **内置免 SMB 局域网直读模式 + 防静默确认弹窗（2026-12-25）**：新增纯标准库 `LanStreamServer.kt`（HTTP/1.1 Range 流服务器，默认端口 `18770`，一次性随机 token，任务完成自动注销/关闭）；顶部新增遥控器可聚焦「`直读: 关/开`」设置按钮，持久化「内置局域网直读模式」与「`>180MB` 自动探测并弹窗确认」双开关。遇到无法本地剥离且 `>180MB` 的大片时，未常驻开启绝不静默执行，强制弹出「本次开启直读 / 始终开启并继续 / 取消」确认框。
   - 兼容 Android 8.0+ / Leanback D-Pad 遥控器与普通触屏；支持本机与外挂/挂载硬盘扫描（`/storage/`、`/mnt/usb`、`/mnt/media_rw` 及 `getExternalFilesDirs` 卷根推断）。
   - 启动自动 UDP 广播探测内网 `SubNode v1` 节点，也支持手动输入 IP 兜底；系统原生 `MediaExtractor`+`MediaMuxer` 极速剥离音轨上传。
   - 字幕写回视频同目录 `<stem>.zh.srt` 后，一键拉起系统/芝杜原装播放器，保留杜比视界/HDR/全景声。
   - **实机修复（2026-12-26）**：
     - **根治 `EACCES (Permission denied)`**：将 `targetSdk` 调整为 `29`（`versionCode 2` / `0.2.0-demo`）配合 `requestLegacyExternalStorage="true"` 解除定制 TV ROM 下的 Scoped Storage 限制；移除 `READ/WRITE_EXTERNAL_STORAGE` 的 `maxSdkVersion="32"`；启动自动弹出原生运行时读写授权框；任务开始前增加读权限预检友好提示；写入 `.zh.srt` 遇外置盘写保护时自动降级保存到 `Downloads/LiveSub/` 或 App 专属目录，绝不丢字幕。
     - **存储权限防崩溃逐级降级**：补齐 `READ_MEDIA_VIDEO`/`READ_MEDIA_AUDIO` 声明；点击权限按钮优先走原生运行时读写弹窗，再按「所有文件访问（单应用页）→ 所有文件访问（总表）→ 应用详情页 → 手动指引对话框」逐级降级，彻底消除部分 TV/芝杜 ROM 缺设置页导致的闪退。
     - **目录回退与磁盘切换**：路径栏新增「`⬅ 返回上级`」和「`💾 磁盘`」遥控器可聚焦按钮，文件列表首行置顶「`.. 返回上一级` / `.. 返回磁盘列表`」，并改用 `OnBackPressedDispatcher` + 导航栈安全回退（根目录再按一次返回退出）。
   - **实机升级 `v0.3.0-demo`（`versionCode 3`，2026-12-26）**：
     - **外置盘 SAF 持久化直接写入（`SafStorageHelper.kt`）**：POSIX 写入被拒后自动回退 SAF 目录树写入（使用 `application/octet-stream` MIME 防 `.txt` 后缀），支持 `StorageVolume.createOpenDocumentTreeIntent()` 一键授权并持久化路径映射（兼容 `/storage/`、`/mnt/media_rw/`、`/mnt/usb/` 及芝杜自定义挂载路径）；支持将已暂存在 `Download/LiveSub` 的字幕一键/批量移入原视频同目录。
     - **生成完成导航页 + 已生成字幕导航中心**：生成完成后自动弹出 TV 遥控器友好导航页（状态/原因、前 3 条字幕预览、一键授权移入原盘、一键跳转并高亮聚焦 `.zh.srt` 所在目录、一键播放并排队后续剧集）；顶部新增「`已生成`」入口，底部新增「`定位字幕`」按钮。
     - **防重复识别索引（`SubtitleIndexStore.kt`）**：同时检测视频同目录、持久化历史索引与 `Download/LiveSub` / App 专属目录，列表明确标注 `已有中字`（绿）/ `已生成(暂存)`（琥珀）/ `双语字幕`（绿）；点击已翻译视频或 `.zh.srt` 时在检查 PC 连接前直接拦截，弹出导航操作页（防重复算力浪费，仍保留显式「强制重新识别翻译」入口）。
     - **后台批量队列（`BatchSubtitleService.kt` + `SubtitleQueueManager`）**：引入前台服务（`dataSync`）托管整季队列与 `LanStreamServer`，支持「观看本集 + 后台自动处理后续 N 集」与当前目录全部生肉/多选批量入队；自然集数排序（`E02` 在 `E10` 前），自动跳过已翻译剧集，入队前统一弹窗确认 `>180MB` 直读与外置盘写权限（绝不后台静默开启直读）；网络轮询支持 5 次瞬时抖动重试。
     - **测试与构建**：`:app:testDebugUnitTest :app:assembleDebug` `BUILD SUCCESSFUL`（`LanStreamServerTest` 1/1、`SubNodeProtocolTest` 1/1、`TvBatchAndStorageTest` 5/5 全部通过）；已部署至 `<Desktop>\LiveSubTV-demo.apk`（`6,950,409` 字节）。
   - **实机修复 `v0.3.1-demo`（`versionCode 4`，2026-12-26）**：
     - **修复队列运行时 TV 光标自动弹回顶部「队列 1」**：根因为每 800ms 进度更新时 `renderQueueSnapshot()` 无条件调用 `adapter.notifyDataSetChanged()` 销毁当前聚焦的 ViewHolder。已为 `MediaAdapter` 启用 `stableIds`（FNV-1a 64-bit 稳定 ID）并禁用 `rvFiles.itemAnimator`；`renderQueueSnapshot()` 仅在按钮文字或文件队列状态真正变化时局部 `notifyItemChanged`；`refreshCurrentDirInPlace()` 改为原地 diff 更新，列表增删时精确恢复原聚焦行焦点。
   - **实机修复 `v0.3.2-demo`（`versionCode 5`，2026-12-26）**：
     - **无 SAF 电视外置盘写入三层方案**：① 修复 `SafStorageHelper.buildAuthorizeDiskIntent` 对卷 Intent 与通用 `ACTION_OPEN_DOCUMENT_TREE` 的独立可解析性回退；② 新增 `showAlternativeWritePermissionDialog`（自动诊断 Android 版本、`isExternalStorageManager()` 及区分 `EACCES` vs `EROFS` 只读文件系统挂载），在无 SAF 时按优先级跳系统「所有文件访问 / 应用详情页」，并通过 `pendingAllFilesAction` 在返回 App 后**自动迁移暂存字幕到原视频盘**；③ 针对彻底隐藏入口的精简 TV ROM，内置展示本机局域网 IP 与两行 ADB 永久授权命令 + 一键重试；④ 升级 `launchExternalPlayer` 自动附带暂存 `.zh.srt` 的 `FileProvider` URI 与多播放器通用字幕 Extras（`subs`/`subs.enable`/`subtitles_location`/`subtitle_path`）。
     - **测试与构建**：`LanStreamServerTest` 1/1、`SubNodeProtocolTest` 1/1、`TvBatchAndStorageTest` 6/6（新增 `safDetectsReadOnlyFileSystemErrors`）全部通过。
   - **双端联动 `v0.3.3-demo`（`versionCode 6`，2026-12-26）**：
     - **TV 端接入 PC SMB 自动回写**：`WriteMethod.PC_SMB`；`SubNodeClient` 提交任务时附带 `source_path` 并新增 `requestSmbWriteback`；`BatchSubtitleService` 收到 PC 已回写的 `sidecar_path` 时直接登记 `inSameDir = true`；`MainActivity` 移入暂存字幕失败时自动委托电脑 SMB 写回，无 SAF 弹窗置顶「通过电脑 SMB 直写原视频盘（免权限推荐）」；`:app:testDebugUnitTest :app:assembleDebug` `BUILD SUCCESSFUL`，已部署至桌面 `LiveSubTV-demo.apk`。
   - **Android TV `v0.4.0-demo`（`versionCode 7`，2026-12-26）**：
     - **修复无法播放与选择播放器焦点跳回顶部**：新增 `PlayerManager.kt`，对芝杜/OEM/Kodi 放开 `StrictMode` 并优先传原生 `file://` URI + 精确 MIME（`video/x-matroska` 等），对 VLC/MX/Nova/Plex 等显式 `grantUriPermission` 并修复 `ClipData` 双 URI；替换系统 `createChooser` 为原生 D-Pad 弹窗，后台队列运行时保持已有视频「立即播放 / 定位字幕」按钮可见，所有状态文字仅在变化时刷新。
     - **自动 / 手动双播放模式 + 记住选择**：自动模式探针优先拉起本机自带硬件播放器；手动模式列出本机全部已安装播放器（含 Plex/Kodi/VLC/Nova/MX/Jellyfin/Emby）；弹窗内置「记住我的选择，以后不再每次询问」，顶部新增「`播放: 自动/手动`」设置按钮。
     - **验证与部署**：`:app:testDebugUnitTest :app:assembleDebug` `BUILD SUCCESSFUL`（`LanStreamServerTest` 1/1、`SubNodeProtocolTest` 1/1、`TvBatchAndStorageTest` 7/7 全部通过）；已部署至桌面 `LiveSubTV-demo.apk`（`6,985,017` 字节）。

   - **PC 端 `v0.5.0` 升级（2026-12-26，安全归档于 `dist/v0.5.0/LiveSubNode.exe`，2,177,024 字节，0 warnings）**：
     - **L1 内嵌官方中字检测与秒提（`media.rs`）**：新增 `inspect_embedded_subtitles*` 与 `extract_embedded_zh_srt*`；识别到完整官方中文字幕轨时直接零 AI 秒提，且外语快翻通道明确跳过中文轨；新增 `convert_subtitle_bytes_to_utf8_srt`（自动处理 UTF-8 / UTF-16LE/BE / GB18030 及 `.ass/.ssa/.vtt/.srt`）。
     - **L2 在线现成中字搜索与下载（`online_subs.rs`）**：内置免 Key 迅雷字幕源 + 可选 Assrt（伪射手 Token 经 DPAPI 加密）；支持片名/季集号清洗、双语/简体/季集精准打分、HTTPS-only + SSRF 防护、下载后统一标准化为 UTF-8 BOM `.zh.srt` 并自动写回原视频同目录或走 SMB 直写电视盘。
     - **ASR 自由模型选择器与云端 API（`asr_models.rs`）**：硬件分级推荐 + 5 款本地 ASR（内置 `Qwen3-ASR 1.7B` + 4 款 Whisper 一键下载含 `whisper-cli.exe` 自动安装与镜像回退，推理子进程退出即零显存）；对称新增云端 ASR API（Groq / SiliconFlow / OpenAI / 自定义，DPAPI 加密与 0.6s 静音测速）；`worker.rs` 整合 L1 → 外语快翻 → 云端 ASR/Whisper/Qwen3 三路。
     - **HTTP 与 UI**：新增 `/v1/subtitles/*`、`/v1/asr/*` 路由；工作台新增内嵌官方中字秒提提示与网上现成中字搜索栏，「本地模型」拆分为 ASR 与 LLM 对称分区，「API 接口」新增云端 ASR API 与可选 Assrt Token（`EmDashCount=0`）。
     - **验证**：`cargo test --workspace` 全绿、`cargo build --release -p livesub-node` **0 warnings**，隔离端口 `18869` 实测 `/v1/asr/catalog` 与 `/v1/subtitles/online/search`（命中 20 条，Top 1 为 `简英双语 SRT`），桌面原 `18769` 进程全程存活（`ok`）。
   - **Android TV `v0.5.0-demo`（`versionCode 8`，2026-12-26，安全归档于 `dist/v0.5.0/LiveSubTV-v0.5.0.apk`，6,998,289 字节）**：
     - 选中未翻译视频时弹出 D-Pad 友好选择器：① 搜索网上现成中字（秒出，支持 SMB 直写或本地兜底落盘并自动登记防重复索引）② AI 生成 / 自动提取内嵌字幕 ③ 批量排队后续剧集；连老版本 PC（`404`）时清晰提示降级。
     - `:app:testDebugUnitTest :app:assembleDebug` 全部通过（新增 `parsesOnlineSubtitleSearchAndDownloadResponses` 单测）。

   - **PC 端 `v0.5.1` 调优（2026-12-26，已部署桌面 `LiveSubNode.exe`，`2,190,848` 字节，0 warnings）**：
     - **电视短句断句节奏控制**：针对 VLOG 实拍图中 155 字符 / 4 行糊屏问题，收紧 Silero VAD 切段阈值与 Whisper `-ml`/`-sow` 词边界限长；在 `sub-core` 新增 `split_long_subtitles`（`[20%, 80%]` 扫描强句末/弱停顿/词边界，递归深度 4，按加权长度分配时间轴并含实拍图原句回归单测）；工作台新增 3 档「字幕断句节奏」选择器（`紧凑短句` / `标准影视` 默认 / `宽松长句`，`GET/POST /v1/settings`）。
     - **德语/欧洲小语种防漏翻护栏**：`sub-translate` 强化批量/单句 Prompt（显式覆盖德语/丹麦语等，严禁照搬原文），新增 `is_untranslated_foreign` 检测原样照搬或大段残留外语并自动触发强约束单句重翻（放行专有名词）；本地模型目录更新 `gemma4:e4b` 与 `qwen3:8b` 的「德语/小语种推荐」说明。
     - **验证**：`cargo test --workspace` 全绿、`EmDashCount=0`、`cargo build --release -p livesub-node` **0 warnings**，隔离端口 `18869` 验证 `/v1/version` (`0.5.1`) 与 `/v1/settings` 通过。

   - **Android TV `v0.6.0-demo` & PC `v0.5.2`（2026-12-26，已部署桌面）**：
     - **暖金护眼撞色重设计**：TV 端替换为暖曜石黑 `#121114` + 焦糖琥珀金 `#E3A25D` + 柔雾丁香紫 `#B497D6` + 鼠尾草灰绿 `#7EA88E` + 柔雾珊瑚红 `#D96B6B`，消除刺眼荧光蓝绿。
     - **在线版本更新与公告栏**：新增 `UpdateChecker.kt`（语义化版本对比 + 公网 HTTPS 校验 + 兼容 GitHub Releases/自定义清单），顶栏新增「更新」按钮，首次升级自动弹出更新说明与修复公告栏（仅一次）。
     - **安全删字幕闭环**：长按遥控器确认键（或弹窗内菜单按钮）可删除字幕文件（严格白名单 `.srt/.ass/.ssa/.vtt`，绝不误删视频）；本机/SAF 无权时自动委托 PC `POST /v1/smb/delete-subtitle` 经 SMB 安全删除，并自动清理防重复索引与原地刷新列表保持焦点。
     - **验证**：`cargo test --workspace` 与 Android `:app:testDebugUnitTest :app:assembleDebug` 全绿（新增 `deletes_only_subtitle_files_and_refuses_videos` 与 `UpdateCheckerTest`），隐私扫描 `CLEAN_ZERO_HITS`。

   - **Android TV `v0.6.1-demo`（`versionCode 10`，2026-12-28，已归档 `dist/v0.6.1/` 并部署桌面 `LiveSubTV-demo.apk`）**：
     - **严格三段式解耦漏斗**：新增零依赖 `EmbeddedSubtitleProber.kt`（MKV/WebM 走 EBML `SeekHead`/`Tracks` 毫秒级直读，支持 40GB+ 原盘，MP4/MOV/TS 回退 `MediaExtractor`）及同目录多命名中文外挂识别（`.chs/.cht/.chi/.zh-cn/.zh-tw/.sc/.tc/.中英` 等，不误匹配 `.en.srt`）。点击视频时严格按 **① 本地探测内嵌字幕 → ② 确认无内嵌中字再搜网上下载 → ③ 下载无果才进 AI 听写/翻译** 执行，彻底拆开探测与听写。
     - **命中内嵌中字自动拦截听写**：含 ASS/SRT/PGS 等完整中文轨时直接拦截下载与 ASR，提供「直接播放」「零听写仅提取为外挂 `.zh.srt`（`>180 MB` 非静默确认直读）」及手动覆盖项；字幕组「简体特效」不被误判 forced。
     - **批量队列防重复与免听写保留容器**：`BatchSubtitleService` 逐集先探测跳过已内嵌中字视频；仅有内嵌外语文本字幕时保留原容器上传或直读（`>180 MB` 弹窗确认），交由 PC 直接提取翻译免语音听写。
     - **验证**：新增 `EmbeddedSubtitleProberTest`（6 用例），`:app:testDebugUnitTest :app:assembleDebug` 退出码 `0`。

   - **PC 端 `v0.5.3`（2026-12-27，已部署桌面 `LiveSubNode.exe`）**：
     - **创作者多语言模式（`worker.rs` + `server.rs` + `main.rs` + `index.html`）**：新增「仅听写原语（`target_lang = "none"`，跳过内嵌轨与 Ollama 翻译直出原声 `.srt`）」与「翻译为英文（`target_lang = "en"`，输出 `.en.srt`）」三模式切换，联动双语格式开关（英文模式默认单语便于 YouTube 软字幕，仅听写禁用双语切换）；支持 CLI `--target-lang` / `--mono` 参数；按目标语言动态生成输出后缀与下载文件名，且 `.srt` 互翻自动剥离原语言标签并防原地覆盖。
     - **英文翻译提示词与漏翻护栏（`sub-translate/src/batch_llm.rs`）**：为 `en` 目标新增专用批翻/单句/强约束 Prompt（保留 `Rust`/`Vulkan`/`LiveSub`/`GPU`/`API` 等技术名词），扩展 `is_untranslated_foreign` 检测中文原样照搬或大段残留中文并自动触发重翻。
     - **验证**：`cargo test --workspace` **58/58 通过**、`EmDashCount=0`、`cargo build --release -p livesub-node` **0 warnings**，已嵌入图标部署至桌面 `LiveSubNode.exe`，隔离端口 `18869` 冒烟验证 `/v1/version` (`0.5.3`)、首页按钮文案与 `translate-srt` `target_lang=none` 返回 `400` 全部通过。

   - **PC 端 `v0.5.4`（2026-12-27，已部署桌面 `LiveSubNode.exe`）**：
     - **中文口播润色 + 一键双出英文（`batch_llm.rs` + `subnode.rs` + `worker.rs` + `server.rs` + `main.rs` + `index.html`）**：新增「口播润色（`target_lang = "polish"`）」模式，自动纠错/补标点/去「那个」「呃」「嗯」等口癖并规范 `Rust`/`Vulkan`/`LiveSub`/`GPU`/`API` 等技术名词（跳过内嵌轨与外语漏翻误报）；新增 `also_translate_en` 开关与向后兼容 `JobInfo` 字段（`secondary_sidecar_path`、`has_secondary_srt`），润色完 `.zh.srt` 后热复用 Ollama 直接以同一套时间轴精翻出单语 `.en.srt` 并同步落盘/提供 `/result.en.srt` 下载；支持 CLI `--also-en`。
     - **验证**：`cargo test --workspace` **60/60 通过**、`EmDashCount=0`、`cargo build --release -p livesub-node` **0 warnings**，已嵌入图标部署至桌面 `LiveSubNode.exe`，隔离端口 `18869` 冒烟验证 `/v1/version` (`0.5.4`)、首页按钮文案与 `/result.en.srt` `404` 全部通过。

## 下一步
1. 双击桌面新版 `LiveSubNode.exe`（`v0.5.4`），电视端覆盖安装新版 `LiveSubTV-demo.apk`（`v0.6.1-demo`）。
2. 在芝杜真机验证内嵌中字/外语字幕/纯生肉三种片源的三段式流程及批量跳过表现；确认无误后推送至 GitHub。
