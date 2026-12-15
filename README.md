# LarpPhone Android 0.2.1

把本地 Android 11 的画面和触控接到 LarpCity 的原版游戏手机里。手机模型、桌面和图标选择沿用游戏界面，Android 和 APK 在电脑上的无窗口模拟器进程里运行。实验版，适用于 Windows x64 单机环境。

| 手机图标 | 功能 |
| --- | --- |
| Bing | WebView2 移动网页，支持中文输入 |
| 网易云音乐 | 默认打开网易云官方移动网页。原生 APK 模式需要另行开启 |
| NHK 新闻 | 官方日文 NEWS WEB，首次使用可能出现 NHK ONE 确认页 |
| Android 11 | 专用虚拟设备的完整桌面。向上拖动打开应用列表，点击图标运行已安装的 APK |

**兼容性** 测试设备使用 Google APIs Android 11 x86_64 r16，支持 ARM 转译。桌面、打开应用列表、点击系统时钟、返回桌面都通过了实机模拟器测试。网易云音乐 9.6.43 官方 32 位和 64 位 APK 可以安装，启动时均在 MyJni.load 报 UnsatisfiedLinkError 并退出。请优先用网页入口。网页的播放权限、登录和地区限制由服务提供方决定。

### 0.2.1 画面修复

修复 Windows 上 Android 画面逐渐错位、偏绿、上下循环的问题。插件使用 ADB 的二进制输出模式接收屏幕数据，并检查每帧的长度、尺寸、行宽和像素格式。检测到帧头异常或数据中断时会回退到单帧截图。升级只需退出游戏后替换手机 DLL，可保留 0.2.0 的 ROM 和手机配置。

## 手机操作

![返回、退格和确认](icons/controls.png)

网页和 Android 共用底栏，应用画面缩放到按键上方，鼠标和手柄指针都能点按。返回走网页历史记录或 Android 系统返回。退格模拟 Backspace，删除光标前一个字符或选区。确认模拟 Enter，具体动作由应用决定，例如搜索、提交或换行。键盘也支持 Backspace 和 Enter。

## 安装手机插件

准备兼容的 LarpCity 和 Edge WebView2。上游针对游戏 1.0.2.1 开发，其他版本的 UI 可能不兼容。构建需要支持 Rust 2024 的工具链、MSVC C++ 构建工具和 Windows SDK。已取得编译版时跳过构建，退出游戏，备份原插件，将 larp_phone_web.dll 放入 Larp 的 mods 子目录。不要同时加载其他版本的手机 DLL。

~~~powershell
cargo build --release --locked
$larp = 'D:\Games\Larp'
Copy-Item -LiteralPath '.\target\release\larp_phone_web.dll' -Destination "$larp\mods\larp_phone_web.dll"
~~~

在启动游戏的环境中设置 LARP_PHONE_WEB=1 和 LARP_PHONE_WEB_KEY=F1，手柄可启用 LARP_TRAINER=1。若启动器清空环境变量，在清空之后设置。F1 快捷键仍用于 Bing 及退出当前应用。打开原版手机，从桌面选择其他图标。Esc 关闭应用，Ctrl+B 返回。应用打开期间键鼠由手机接管。

## 配置 Android 11

1. 从 [Android 开发者网站](https://developer.android.com/studio) 获取 Android SDK，在专用目录安装 Platform Tools、Android Emulator 和 Android 11 Google APIs x86_64 系统镜像。通过 SDK Manager 查看并处理许可。建议预留 30 GB，实际空间随应用数量增长。脚本使用已有硬件加速能力，不会更改 Windows 功能。
2. 将以下路径替换为本机路径。在 PowerShell 中运行脚本，创建专用设备 LarpPhone11，并在 Larp 的 mods 子目录中创建 LarpPhone-Android。Runtime 是指向专用 SDK 的 Windows 目录联接，包含本机镜像、虚拟设备和应用数据。插件优先读取此目录，保留 phone-android.txt 供旧版使用。不要移动、递归清理或打包联接内的文件。ADB 使用专用端口 5041，模拟器使用 5576 和 5577。请确保它们可用。仅使用可信任的 SDK 目录和 APK。

~~~powershell
sdkmanager --sdk_root=D:\PhoneSdk "emulator" "platform-tools" "system-images;android-30;google_apis;x86_64"
.\scripts\Setup-Android.ps1 -SdkRoot D:\PhoneSdk -LarpRoot D:\Games\Larp -MemoryMB 4096 -StorageGB 16
# 可选。安装或更新一个本地 APK
.\scripts\Setup-Android.ps1 -SdkRoot D:\PhoneSdk -LarpRoot D:\Games\Larp -Apk D:\Downloads\example.apk
~~~

3. 打开手机的 **Android 11**。左键点按，按住并拖动后松开模拟滑动，滚轮上下滚动，右键返回，Home 回安卓桌面。可直接输入英文字母和数字，其他文字请用安卓输入法。画面由 Android 以 RGB 格式通过 ADB 连续传输，静止画面可能没有新帧。画面与输入各自独立处理，连续传输不可用时自动退回逐帧截图。屏幕内容只在内存中处理。音频由模拟器在电脑上播放。
4. 冷启动可能需要几十秒。插件启动的设备会在关闭安卓界面后退出。通过脚本提前启动的设备会留在后台，可加快再次打开的速度。仅预启动时在脚本后添加 -StartOnly。关闭预启动设备前先保存应用内容。下面的命令会检查设备名称。

~~~powershell
$adb = 'D:\PhoneSdk\platform-tools\adb.exe'
$name = [string](& $adb -P 5041 -s emulator-5576 emu avd name | Select-Object -First 1)
if ($name.Trim() -eq 'LarpPhone11') { & $adb -P 5041 -s emulator-5576 emu kill }
~~~

## 运存和存储

在 Larp 的 `mods\LarpPhone-Android\phone.ini` 中调整设置。脚本会保留已保存的配置，显式参数优先。

~~~ini
memory_mb=4096
stream_width=432
~~~

- memory_mb 可选 2048、2560、3072、4096。未指定时默认 2048。修改后在安卓设备下次冷启动时生效。主机可用内存不足时可调回 2048。
- stream_width 可选 288、360、432。传输宽度越低，占用的带宽越少。高度按 9∶16 计算，触控位置对应原始 432×768 屏幕。关闭并重新打开手机应用生效。
- StorageGB 仅用于创建新设备，默认 16 GB。已有设备的数据分区不会自动调整。升级时保留原设备和数据，扩容前应先完整备份。
- Android 11 运行时和系统镜像由使用者从 Google 获取。游戏内点击图标即可启动后台设备，APK 由安卓系统执行。仓库中不提供 SDK、ROM、用户数据或第三方 APK。

## 兼容性和排查

- **网易云音乐原生模式** 仅用于兼容性测试。安装[官方 APK](https://music.163.com/download) 后，运行配置脚本时加 -UseNativeMusic，要求已安装 com.netease.cloudmusic。若进程退出或桥接失败，网易云图标会回到网页。再次运行普通配置命令可恢复网页默认值。直接在安卓桌面启动 APK 时，崩溃后由安卓系统处理。
- **点 Android 11 后退出** 检查 Larp\phone-android.txt、SDK 里的 emulator.log 或 setup.log 和 setup.err。Larp\logs\larp-phone-web.log 中的 Android framebuffer connected 表示插件收到了画面。未配置 Android 时三个网页入口仍可独立使用。
- **隐私** 应用首次运行的条款由使用者自行确认。请不要在测试镜像里保存敏感信息，也不要把 SDK 目录、镜像、配置和日志上传到仓库。
- **回滚** 退出游戏，关闭专用设备，移出 phone-android.txt 和可选的 phone-music-android.enabled，把 LarpPhone-Android 文件夹改名为 LarpPhone-Android.disabled，恢复备份的 DLL 及之前的启动设置。虚拟机文件独立保存在 SDK 目录。

## 开发测试

~~~powershell
cargo test --locked --release --lib
# 需要本机 Larp、网络和用脚本预启动的专用设备，桌面时钟图标支持中文、英文和日文
$env:LARP_EXE='D:\Games\Larp\bin\larp.exe'
$env:PHONE_SDK_TEST='D:\PhoneSdk'
cargo test --locked --release --lib -- --include-ignored --skip live_android_music --test-threads=1
# 可选。在专用安卓设备的本地设置搜索框测试退格与确认
$env:PHONE_EDIT_TEST='1'
cargo test --locked --release --lib live_android_home -- --ignored --nocapture
Remove-Item Env:PHONE_EDIT_TEST
# 用静态安卓桌面检查连续传输的颜色和位置，重复两次上滑和返回
cargo test --locked --release --lib live_android_rgb_alignment -- --ignored --nocapture
# 单独诊断真实网易云 APK。已知 9.6.43 在上述镜像上无法通过
cargo test --locked --release --lib live_android_music -- --ignored --nocapture
# 关闭预启动设备后，单独验证插件冷启动及退出
$env:PHONE_TEST_COLD_BOOT='1'
cargo test --locked --release --lib live_android_home -- --ignored --nocapture
Remove-Item Env:PHONE_TEST_COLD_BOOT
~~~

## 来源与许可

基于 [21i0/larp-phone-bing v1.0.0](https://github.com/21i0/larp-phone-bing/releases/tag/v1.0.0)。本项目新增多个手机入口、图标、NHK 加载提示、安卓桌面和兼容性测试。上游源自 [aaddrruuss/larp-phone-mod](https://github.com/aaddrruuss/larp-phone-mod) 和 [ReVIctory](https://github.com/ReTerryDavis/ReVIctory)，感谢 zeex64、SovietBearz0r 及各项目贡献者。

按 [GNU GPL v3](LICENSE) 发布，完整[模组源码](https://github.com/miyuki4832/LarpPhone-Android)可在本仓库获取。游戏、SDK、系统镜像、各 APK、商标及在线服务分别归其权利人所有，需自行获取。非官方项目。
