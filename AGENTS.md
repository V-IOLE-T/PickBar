# PickBar Agent 启动引导 (macOS Fork)

本仓库是 **PickBar**（`com.pickbar.desktop`，Tauri v2 + Rust + React 18）的个人 macOS 深度定制分支。完整架构背景与协议细节记录在本地交接文档：
`/Users/zhenghan/Library/Mobile Documents/iCloud~md~obsidian/Documents/Obsidian-Note/3-资料存档/交接记录/PickBar macOS 划词翻译与 AI 助手改造交接文档 (Handoff Context).md`（遇到复杂跨模块需求时按需查阅）。

## 1. 标准测试、构建与部署命令

不要依赖全局 `pnpm` 或 `osascript`，统一直接调用 `./node_modules/.bin/*` 并显式传入本地 Cargo 路径：

1. **运行全量 Rust 单元测试（修改后端代码后必跑）**：
   ```bash
   CARGO_HOME="/Users/zhenghan/.cargo" RUSTUP_HOME="/Users/zhenghan/.rustup" PATH="/Users/zhenghan/.cargo/bin:$PATH" cargo test --manifest-path src-tauri/Cargo.toml --no-fail-fast --offline
   ```
2. **前端校验打包 + Tauri Release `.app` 构建**：
   ```bash
   CARGO_HOME="/Users/zhenghan/.cargo" RUSTUP_HOME="/Users/zhenghan/.rustup" PATH="/Users/zhenghan/.cargo/bin:$PATH" ./node_modules/.bin/tsc --noEmit && ./node_modules/.bin/vite build && CARGO_HOME="/Users/zhenghan/.cargo" RUSTUP_HOME="/Users/zhenghan/.rustup" PATH="/Users/zhenghan/.cargo/bin:$PATH" ./node_modules/.bin/tauri build --bundles app --config '{"build":{"beforeBuildCommand":""}}'
   ```
3. **清理副产物并执行本地 Ad-hoc 重签名校验**：
   ```bash
   rm -f src-tauri/gen/schemas/macOS-schema.json && xattr -cr src-tauri/target/release/bundle/macos/PickBar.app && codesign --force --deep --sign - src-tauri/target/release/bundle/macos/PickBar.app && codesign -vvv --deep --strict src-tauri/target/release/bundle/macos/PickBar.app
   ```
4. **覆盖安装到 `/Applications` 并重启（交由宿主终端执行，规避 LaunchServices `error -600`）**：
   ```bash
   bash /Users/zhenghan/Documents/GitHub/PickBar/scripts/install-macos.sh
   ```

## 2. 检索与编辑约束

* **限定搜索目录**：执行 `grep` 时必须将路径限定在 `src` 或 `src-tauri/src`，严禁在仓库根目录直接扫描（会扫入 `src-tauri/target/` 与 `node_modules/` 导致超时）。
* **注意 CRLF 行号差异**：`src-tauri/src/` 部分文件含 CRLF 行尾，修改前先在单文件内检索目标函数名并查看上下文行号，避免错位替换。

## 3. 三大核心架构禁令（严禁回退）

1. **划词与 `Ctrl+C` / `Cmd+C` 复制链路（`src-tauri/src/selection/macos.rs`）**：
   * 严禁将无过滤的合成 `Cmd+C`（`read_via_clipboard`）放回第一取词优先级：在 `agentero`（Electron + ProseMirror + KaTeX 编辑器）中，隐藏数学 `<textarea>` 会长期滞留在 `document.activeElement`，发送 `Cmd+C` 会被其劫持并写出旧公式（如 $$ \mathrm{Soft}(a,\theta)=\mathrm{sign}(a)\cdot\max(|a|-\theta,0), $$ ）。
   * 严禁把传统 `AXSelectedText` 放在 `AXSelectedTextMarkerRange` 之前，也严禁在内层 `<div contenteditable="true">`（`AXTextArea`）提前 `break` 停止向上遍历：Chromium 的 `AXTextArea` 基于 `CFRange` 切片扁平 `AXValue`，会被前文 KaTeX 零宽字符 `U+FEFF` 推偏 `+N` 个 UTF-16 码元。必须保持「按 PID 开启 `AXManualAccessibility` -> 向上遍历 14 层直达顶层 `AXWebArea` -> 优先 `AXSelectedTextMarkerRange`（`AXStringForTextMarkerRange` / `AXBoundsForTextMarkerRange`） -> 起止坐标 `AXStaticText` 叶节点校验与 `repair_shifted_ax_text_with_leaves` 偏移自愈 -> `heal_manual_copy_if_needed` 双向修复 GUI 应用 `Ctrl+C` 与被劫持 `Cmd+C`（终端应用放行 `SIGINT`）」。
2. **浮动 `toolbar` 零抢焦点与悬浮层过滤（`tauri.conf.json`、`windows.rs`、`selection/macos.rs`）**：
   * `toolbar` 必须保持 `"focusable": false`、`NSStatusWindowLevel (25)`、WindowServer 非激活面板属性（`NSPanel` 的 `NSWindowStyleMaskNonactivatingPanel` + `NSWindow` 的 `_setPreventsActivation: true`）与 `[ns_window orderFrontRegardless]`，严禁调用 `win.show()` 或在拖拽握把时调用 `activateIgnoringOtherApps:`。
   * `inspect_point_window_owner` 遍历窗口栈时，外部进程窗口仅在 `kCGWindowLayer == 0` 时才判定遮挡了 PickBar（严禁在 `layer != 0` 的第三方桌面悬浮层提前 `break`）；同时识别 `layer > 0` 的第三方截图框选遮罩（如 `CleanShot X`、`screencaptureui`、`Shottr`、`Snipaste` 等）及松手即关闭的瞬态框选层，并在 `read_via_clipboard` 中校验 `mouseUp` 后的 `NSPasteboard.changeCount` 与异步写入的截图图片 UTI，严禁把旧剪贴板快照覆盖回刚截好的新截图上。
   * `toolbar` 按钮固定顺序排列，默认纯白中性样式，仅由 `toolbar:cursor` 驱动 `.hovered` 蓝色悬停态，点击由原生 `NSEvent` 发射 `toolbar:native-click` 绕过 `WKFlippedView` 吞首击；外部点击 `OutsideClick` 先通过 `AXUIElementCopyElementAtPosition` 解析真实可点击窗口 PID（兼容 `iTerm2` F12 Hotkey Window、`Raycast` 等 `layer > 0` 悬浮窗），且 `yield_focus_from_pinned_windows` 仅在 PickBar 自身持有 `isActive` 或 `isKeyWindow` 时才向目标进程移交焦点，空闲态下严禁调用 `activateWithOptions:` 抢夺悬浮窗焦点。
3. **TCC 权限静默原则（`lib.rs`、`SettingsView.tsx`）**：
   * 启动、轮询、划词、快捷键截图在缺少「辅助功能」或「屏幕录制」权限时必须静默跳过，严禁自动弹窗；仅允许在「偏好设置」内由用户点击 **`弹出系统授权`** 手动触发。

## 4. 核心文件速查路由

* `src-tauri/src/selection/macos.rs`：`CGEventTap` 钩子、`AXWebArea` 选区提取、叶节点偏移自愈、`Ctrl+C` / `Cmd+C` 剪贴板防劫持同步。
* `src-tauri/src/windows.rs`：跨屏逻辑点定位、`toolbar` 原生拖拽/点击/悬停监听、`result` 无边框窗口原生 Cocoa 8 方向缩放（上限 `3200 x 3600`）、协同焦点归还。
* `src-tauri/src/lib.rs`：`AppState`、Tauri IPC 命令（`trigger_toolbar_action` 强制读取 `state.last_selection`）、托盘与快捷键编排。
* `src-tauri/src/prompts.rs` & `doubao.rs`：多轮对话 `ChatTurn` 历史拼接、豆包直连/按需 WebView/识图/哔哩翻译/OpenAI 兼容流式推理。
* `src/views/ToolbarView.tsx`：`findToolbarTargetAtPoint` 坐标命中、`toolbar:native-click` 与 `toolbar:cursor` 响应。
* `src/views/ResultView.tsx`：可滚动多轮对话线程 `turns`、智能底部跟随、单轮朗读/复制/重试。
* `src/views/SettingsView.tsx`：后端配置、自定义 Prompt、生词本导出、手动 **`弹出系统授权`** 入口。
* `scripts/install-macos.sh`：注销旧 LaunchServices 条目、无扩展属性拷贝、重签名并以新实例拉起 `/Applications/PickBar.app`。
