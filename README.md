<img src="assets/logo.svg" width="160" alt="OpenSparklinkHub">

# OpenSparklinkHub

双子星磁轴键盘的原生 Windows 驱动，可替代[网页驱动](https://v2-dev.xsyd.top/connect)完成日常配置。基于 Rust 与 Slint，不依赖浏览器内核或 WebView2。

程序为单个可执行文件，免安装，启动迅速，常驻托盘时资源占用极低。所有设置直接写入键盘，更换电脑后依然有效。

<img src="assets/screenshot.png" width="800" alt="高级键页面">

- 配置：四组配置切换与重命名
- 触发性能：逐键触发行程、RT、死区，磁轴校准
- 改键：默认层与 Fn1–Fn3 层
- 高级键：DKS、MPT、MT、TGL、END、SOCD、RS
- 灯光：灯效、亮度、速度、颜色，逐灯自定义
- 宏：16 组，共 960 个动作
- 设备：回报率、系统布局、灯光休眠、防抖优化、恢复出厂设置

左键单击托盘图标打开小窗，点击其他位置自动关闭，展开后进入完整界面。托盘右键菜单可切换配置和设置开机自启。打开窗口时会检查 GitHub Release 上的新版本，每天最多一次，在完整界面左下角一键更新。界面支持中文、英文、日文和韩文，跟随 Windows 显示语言，其他语言显示英文。译文在 `lang` 目录。

已适配 AE64-MAX（固件 0.0.9.0）。固件升级、轴体类型选择和配置分享请使用网页驱动。修改按键设置时，请先松开对应按键。

## 构建

需要 Rust 1.89 或更高版本，以及 Visual Studio C++ 生成工具。

```
cargo build --release
```

输出位于 `target/release/sparklink.exe`。单元测试使用 `cargo test` 运行；标记为 `ignored` 的测试需要连接键盘，并会临时改写其设置。

## 许可

本项目为非官方项目，以 [MIT 协议](LICENSE)发布。界面使用 Slint，遵循 Slint Royalty-free License。Logo 版权归双子星官方所有，不在 MIT 协议范围内。

[![Made with Slint](https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-dark.png)](https://slint.dev)

---

# English

OpenSparklinkHub is a native Windows driver for Sparklink magnetic-switch keyboards, replacing the [web driver](https://v2-dev.xsyd.top/connect) for everyday configuration. It is built with Rust and Slint and requires no browser engine or WebView2.

It ships as a single portable executable that starts quickly and has a minimal footprint in the tray. All settings are written directly to the keyboard and carry over to any computer.

- Profiles: switch between and rename four profiles
- Actuation: per-key actuation point, rapid trigger and dead zones, plus switch calibration
- Key remapping: base layer and Fn1–Fn3
- Advanced keys: DKS, MPT, MT, TGL, END, SOCD, RS
- Lighting: effects, brightness, speed, colour and per-LED customisation
- Macros: 16 slots, 960 actions in total
- Device: polling rate, system layout, lighting sleep, debounce optimisation, factory reset

Left-click the tray icon to open the compact window, which closes when it loses focus, or expand it for the full interface. The tray icon's context menu switches profiles and toggles launch at startup. New versions on GitHub Releases are checked for when the window opens, at most once a day, and installed with one click from the bottom left of the full interface. The interface is available in Chinese, English, Japanese and Korean and follows the Windows display language, falling back to English. Translations live in `lang`.

The AE64-MAX (firmware 0.0.9.0) is supported. Use the web driver for firmware updates, switch type selection and profile sharing. Release a key before changing its settings.

## Building

Requires Rust 1.89 or later and the Visual Studio C++ build tools.

```
cargo build --release
```

The executable is written to `target/release/sparklink.exe`. Run the unit tests with `cargo test`; tests marked `ignored` require a connected keyboard and temporarily overwrite its settings.

## License

This is an unofficial project released under the [MIT License](LICENSE). The interface is built with Slint under the Slint Royalty-free License. The logo belongs to the keyboard's manufacturer and is not covered by the MIT License.
