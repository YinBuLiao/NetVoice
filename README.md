# NetVoice — 局域网超低延迟音频传输软件

基于 **Tauri v2 + Rust + React** 打造的 Apple 风格桌面应用，专为 **Windows 游戏电脑 → Mac 扬声器** 等跨平台局域网低延迟声音播放场景设计。

## 核心特性

- **局域网自动发现**：同时使用 UDP 多播（`239.255.77.88:19820`）与子网广播，同一局域网启动 NetVoice 的 Windows 与 Mac 设备会自动出现在左侧设备列表（同时支持手动输入 IP 直连）。
- **一键切换输入端 / 输出端**：
  - **输入端（发送本机声音）**：
    - Windows 原生 **WASAPI Loopback**，零配置直接内录游戏与系统声音（无需虚拟声卡）。
    - macOS 14.2+ 原生 **CoreAudio Process Tap** 系统声音内录（同时也支持选择麦克风 / BlackHole 等输入设备）。
  - **输出端（扬声器播放）**：
    - 低延迟 CoreAudio / WASAPI 直接输出到选定扬声器或耳机（默认 128 帧硬件缓冲）。
- **游戏级低延迟音频引擎**：
  - **48 kHz / 16-bit 无损立体声 PCM** 通过 UDP 直传，**0 ms 编解码延迟**，局域网带宽仅约 `1.54 Mbps`。
  - 4 档可调缓冲：`极速 6ms` / `电竞 12ms` / `均衡 20ms` / `稳定 40ms`。
  - **自适应时钟漂移补偿**（微重采样消除 Windows 与 Mac 声卡晶振误差，长时间游玩不积累延迟、不爆音）。
- **Apple 风格可视化 UI**：
  - 遵循 macOS Sequoia/Sonoma 设计语言，支持浅色 / 深色 / 跟随系统自适应。
  - 实时双声道电平表（20 FPS）、AirPlay 风格路由图、实时 RTT / 抖动缓冲 / 总延迟 / 码率 / 丢包监测。
  - 系统托盘/菜单栏驻留，关闭窗口后后台持续播放。

---

## 推荐用法：Windows 玩游戏 + Mac 扬声器低延迟外放

1. **在 Mac 上**：启动 `NetVoice.app`，顶部切换为 **输出端**（默认即为输出端），选择 Mac 扬声器或耳机，延迟模式选 `电竞 12ms`（有线局域网可选 `极速 6ms`）。
2. **在 Windows 上**：启动 `NetVoice.exe`，首次弹出 Windows 防火墙提示时勾选**专用网络**并允许访问。
3. Windows 端默认即为 **输入端**，采集来源保持 `系统声音（WASAPI 游戏/桌面内录）`。
4. 在左侧「局域网设备」列表中点击你的 Mac，即可立即将 Windows 游戏声音低延迟发送到 Mac 扬声器；开启左下角「自动连接上次设备」后，以后开机自动秒连。

---

## 本地开发与打包

### 环境要求
- Node.js 20+ 与 `pnpm`
- Rust stable (`rustc` / `cargo`)
- Windows 编译需安装 [Visual Studio Build Tools (C++ 桌面开发)](https://visualstudio.microsoft.com/visual-cpp-build-tools/)

### 启动开发模式
```bash
pnpm install
pnpm tauri dev
```

### 打包正式安装包
- **在 macOS 上**（产出 `.app` 与 `.dmg`）：
  ```bash
  pnpm tauri build
  ```
  产物位置：`src-tauri/target/release/bundle/macos/NetVoice.app` 和 `src-tauri/target/release/bundle/dmg/`
- **在 Windows 上**（产出 `.exe` 与 `.msi` / NSIS 安装包）：
  ```powershell
  pnpm install
  pnpm tauri build
  ```
  产物位置：`src-tauri\target\release\netvoice.exe` 与 `src-tauri\target\release\bundle\nsis\`

## 端口说明
- `UDP 19820`：局域网设备自动发现（多播 `239.255.77.88` + 广播）
- `UDP 19821`：低延迟实时音频流与 RTT 心跳测速
