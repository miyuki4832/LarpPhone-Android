# LarpPhone Android

在 LarpCity 游戏手机的原始桌面添加 Bing、网易云音乐和 NHK 新闻。网易云支持 Android 11 后端。手机模型、图标列表和选择操作沿用游戏 UI，APK 运行在本机的无窗口 Android Emulator 进程中。实验版，限 Windows x64 单机环境。

| 手机应用 | 运行方式 |
| --- | --- |
| Bing | 移动版 WebView2，支持中文输入 |
| 网易云音乐 | 配置成功后启动专用 AVD，通过 ADB 传输画面和触控。未配置时打开官方移动网页 |
| NHK 新闻 | 官方日文 NEWS WEB，首次使用可能需要在站内确认 NHK ONE 条款 |

## 构建与安装

安装 Rust 2024 工具链、MSVC C++ 构建工具、Windows SDK 和 Edge WebView2。使用自己的游戏文件和兼容的 LarpCity。上游针对游戏 1.0.2.1 开发，其他版本的游戏 UI 可能不兼容。退出游戏，备份现有手机插件，再执行以下命令。示例路径需换成本机目录。

~~~powershell
cargo build --release --locked
$larp = 'D:\Games\Larp'
Copy-Item -LiteralPath '.\target\release\larp_phone_web.dll' -Destination "$larp\mods\larp_phone_web.dll"
~~~

在启动游戏的环境中设定 LARP_PHONE_WEB=1、LARP_PHONE_WEB_KEY=F1，手柄可启用 LARP_TRAINER=1。若启动器会清空环境变量，在清空之后设置。不要同时加载其他版本的手机 DLL。手机打开后选择图标，Esc 退出应用，Ctrl+B 返回。应用打开期间键鼠由手机接管。F1 可呼出 Bing 或退出当前手机应用，实际按键以启动设置为准。

## 可选的 Android 11 模式

1. 从 [Android SDK 官方网站](https://developer.android.com/studio) 获取 SDK，在专用目录安装 Platform Tools、Android Emulator 和 Android 11 Google APIs x86_64 镜像。使用 SDK Manager 检查相应许可。普通 AOSP x86_64 镜像缺少本项目所需的 ARM 转译。推荐预留 12 GB 以上空间。
2. 取得[网易云音乐官方 APK](https://music.163.com/download)。保留自己的本地副本。脚本只为 com.netease.cloudmusic 设置手机入口。
3. 在 PowerShell 7 运行以下示例。首次启动会创建独立的 LarpPhone11 虚拟设备，仅针对 emulator-5576 操作。该端口须空闲。只使用可信任的 SDK 目录和 APK。脚本会在 Larp 目录写入仅包含本机 SDK 路径的 phone-android.txt。

~~~powershell
sdkmanager --sdk_root=D:\PhoneSdk "emulator" "platform-tools" "system-images;android-30;google_apis;x86_64"
.\scripts\Setup-Android.ps1 -SdkRoot D:\PhoneSdk -LarpRoot D:\Games\Larp -Apk D:\Downloads\cloudmusic.apk
~~~

4. 打开手机中的网易云图标。触控支持单击、拖动和滚轮，右键返回。PC 直接输入支持英文字母和数字，其他文字可使用安卓输入法。画面采用 ADB 截帧传输，声音由模拟器在电脑上播放。启动慢或帧率低时可提前启动专用设备。脚本启动的模拟器可用下面的命令关闭，先确认 AVD 名称为 LarpPhone11。

~~~powershell
D:\PhoneSdk\platform-tools\adb.exe -s emulator-5576 emu avd name
D:\PhoneSdk\platform-tools\adb.exe -s emulator-5576 emu kill
~~~

模拟器未启动、APK 缺失或画面传输连续失败时可回退到网页版。跨区访问、登录、歌曲授权、音频播放及第三方应用兼容性取决于服务提供方。应用首次运行的隐私条款由使用者自行决定。不要在测试镜像里放置敏感个人资料。日志位于 Larp\logs\larp-phone-web.log。查找 Android framebuffer connected 可确认画面连接。

禁用安卓模式时把 phone-android.txt 移出 Larp 根目录。完整回滚时退出游戏，恢复备份的 DLL 及之前的启动设置。虚拟机文件独立保存在专用 SDK 目录。

## 测试

~~~powershell
cargo test --locked --release --lib
# 测试真实网页与本机 Larp 文件
$env:LARP_EXE='D:\Games\Larp\bin\larp.exe'
cargo test --locked --release --lib -- --include-ignored --skip live_android_music --test-threads=1
# 需要已启动的专用模拟器和已安装的网易云
$env:PHONE_SDK_TEST='D:\PhoneSdk'
cargo test --locked --release --lib live_android_music -- --ignored --nocapture
~~~

## 来源与许可

基于 [21i0/larp-phone-bing v1.0.0](https://github.com/21i0/larp-phone-bing/releases/tag/v1.0.0)，此版本新增多应用入口、图标、NHK 加载提示、网易云及独立 Android 11 桥接和测试。上游源自 [aaddrruuss/larp-phone-mod](https://github.com/aaddrruuss/larp-phone-mod) 和 [ReVIctory](https://github.com/ReTerryDavis/ReVIctory)，感谢 zeex64、SovietBearz0r 及各项目贡献者。

按 [GNU GPL v3](LICENSE) 发布。本仓库只提供模组源代码和独立安装脚本。游戏、SDK、系统镜像、网易云 APK、商标及在线服务分别归其权利人所有。非官方项目。