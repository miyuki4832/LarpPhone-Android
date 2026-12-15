#Requires -Version 5.1
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$SdkRoot,
    [Parameter(Mandatory)][string]$LarpRoot,
    [string]$Apk,
    [ValidateSet(2048,2560,3072,4096)][int]$MemoryMB=2048,
    [ValidateSet(288,360,432)][int]$StreamWidth=432,
    [ValidateRange(6,64)][int]$StorageGB=16,
    [switch]$UseNativeMusic,
    [switch]$StartOnly
)
$ErrorActionPreference='Stop'
$root=(Resolve-Path -LiteralPath $SdkRoot).Path
$larp=(Resolve-Path -LiteralPath $LarpRoot).Path
if ($Apk) {
    $apkPath=(Resolve-Path -LiteralPath $Apk).Path
    if (!(Test-Path -LiteralPath $apkPath -PathType Leaf) -or [IO.Path]::GetExtension($apkPath) -ne '.apk') {throw 'Specify a single trusted APK file.'}
}
if ($StartOnly -and ($Apk -or $UseNativeMusic)) {throw 'Use -StartOnly on its own.'}
$utf8=[Text.UTF8Encoding]::new($false)
$mod=Join-Path $larp 'mods\LarpPhone-Android'
$settings=Join-Path $mod 'phone.ini'
$runtime=Join-Path $mod 'Runtime'
if(Test-Path -LiteralPath $settings) {
    foreach ($line in Get-Content -LiteralPath $settings) {
        if (!$PSBoundParameters.ContainsKey('MemoryMB') -and $line -match '^memory_mb\s*=\s*(2048|2560|3072|4096)\s*$') {$MemoryMB=[int]$Matches[1]}
        if (!$PSBoundParameters.ContainsKey('StreamWidth') -and $line -match '^stream_width\s*=\s*(288|360|432)\s*$') {$StreamWidth=[int]$Matches[1]}
    }
}
if (!(Test-Path -LiteralPath "$larp\bin\larp.exe")) {throw 'Select the Larp directory containing bin\larp.exe.'}
$adb=Join-Path $root 'platform-tools\adb.exe'
$emu=Join-Path $root 'emulator\emulator.exe'
$prop=Join-Path $root 'system-images\android-30\google_apis\x86_64\build.prop'
foreach ($required in $adb,$emu,$prop) {if (!(Test-Path -LiteralPath $required)){ throw "Missing SDK component $required" }}
if (!(Select-String -LiteralPath $prop -Pattern '^ro\.product\.cpu\.abilist=.*armeabi-v7a')) { throw 'Need Android 11 Google APIs x86_64 with ARM support.' }
$saved=@{}
foreach ($key in 'ANDROID_HOME','ANDROID_ADB_SERVER_PORT','ADB_SERVER_SOCKET','ANDROID_SDK_ROOT','ANDROID_AVD_HOME','ANDROID_USER_HOME','TEMP','TMP','PATH') {
    $saved[$key]=[Environment]::GetEnvironmentVariable($key)
}
try {
$env:PATH="$root\platform-tools;$env:PATH"
$env:ANDROID_HOME=$root
$env:ANDROID_ADB_SERVER_PORT='5041'
$env:ADB_SERVER_SOCKET='tcp:127.0.0.1:5041'
$env:ANDROID_SDK_ROOT=$root
$env:ANDROID_AVD_HOME="$root\avd"
$env:ANDROID_USER_HOME="$root\device"
$env:TEMP="$root\temp"
$env:TMP=$env:TEMP
foreach($folder in 'avd','device','temp') {
    [void][IO.Directory]::CreateDirectory((Join-Path $root $folder))
}
$avd="$root\avd\LarpPhone11.avd"
if (!(Test-Path -LiteralPath "$root\avd\LarpPhone11.ini")) {
$null=New-Item -ItemType Directory -Path $avd -Force
[IO.File]::WriteAllLines("$root\avd\LarpPhone11.ini",[string[]]@("avd.ini.encoding=UTF-8","path=$avd","target=android-30"),$utf8)
$config=@"
AvdId=LarpPhone11
avd.ini.displayname=LarpPhone11
image.sysdir.1=system-images\android-30\google_apis\x86_64\
tag.id=google_apis
tag.display=Google APIs
abi.type=x86_64
hw.cpu.arch=x86_64
hw.cpu.ncore=2
hw.lcd.width=432
hw.lcd.height=768
hw.lcd.density=200
hw.ramSize=$MemoryMB
hw.gpu.enabled=yes
hw.gpu.mode=swiftshader_indirect
hw.keyboard=yes
hw.audioInput=no
hw.camera.back=none
hw.camera.front=none
hw.sdCard=no
hw.gps=no
disk.dataPartition.size=$(1GB*$StorageGB)
skin.dynamic=yes
skin.name=432x768
skin.path=432x768
fastboot.forceColdBoot=yes
"@
[IO.File]::WriteAllText("$avd\config.ini",$config,$utf8)
}
if (!$StartOnly) {
    [void][IO.Directory]::CreateDirectory($mod)
    if (Test-Path -LiteralPath $runtime) {
        $current=Get-Item -LiteralPath $runtime
        if ($current.LinkType -ne "Junction" -or [string]$current.Target -ne $root) {
            throw "Runtime already exists at $runtime and does not point to this SDK."
        }
    } else {
        if ($root.StartsWith($mod+'\',[StringComparison]::OrdinalIgnoreCase) -or $larp.StartsWith($root+'\',[StringComparison]::OrdinalIgnoreCase)) {throw 'Use a separate SDK directory.'}
        $null=New-Item -Path $runtime -ItemType Junction -Target $root
    }
    $lines=@("memory_mb=$MemoryMB","stream_width=$StreamWidth")
    [IO.File]::WriteAllLines($settings,[string[]]$lines,$utf8)
}
$serial='emulator-5576'
& $adb -P 5041 start-server
if ($LASTEXITCODE -ne 0) {throw 'Cannot start ADB'}
$process=$null
if (!(& $adb -P 5041 devices | Select-String -Pattern '^emulator-5576\s')) {
    $options=@('-adb-path',('"'+$adb+'"'),'-avd','LarpPhone11','-port','5576','-no-window','-no-snapshot','-no-boot-anim','-gpu','swiftshader_indirect','-accel','auto','-cores','2','-memory',([string]$MemoryMB))
    $process=Start-Process -FilePath $emu -WorkingDirectory $root -WindowStyle Hidden -ArgumentList $options -PassThru -RedirectStandardOutput "$root\setup.log" -RedirectStandardError "$root\setup.err"
    Write-Output "Starting LarpPhone11, PID $($process.Id)"
}
$deadline=(Get-Date).AddMinutes(6)
$boot=''
do {
    if ($process -and $process.HasExited -and $process.ExitCode) {throw "Android Emulator exited. Check $root\setup.log and setup.err."}
    if (& $adb -P 5041 devices | Select-String -Pattern '^emulator-5576\s+device\s*$') {
        $name=[string](& $adb -P 5041 -s $serial emu avd name | Select-Object -First 1)
        if ($name.Trim() -ne 'LarpPhone11') {throw 'Refusing a different emulator'}
        $boot=([string](& $adb -P 5041 -s $serial shell getprop sys.boot_completed)).Trim()
        if ($boot -eq '1') {break}
    }
    Start-Sleep -Seconds 2
} until ((Get-Date) -gt $deadline)
if ($boot -ne '1') {throw 'Emulator boot timed out'}
& $adb -P 5041 -s $serial shell getprop ro.product.cpu.abilist
if ($StartOnly) {return}
if ($Apk) {
    & $adb -P 5041 -s $serial install -r $apkPath
    if ($LASTEXITCODE -ne 0) {throw 'The APK could not be installed. Check ABI, signature and Android version.'}
}
$marker=Join-Path $larp 'phone-music-android.enabled'
if ($UseNativeMusic) {
    if (!(& $adb -P 5041 -s $serial shell pm path com.netease.cloudmusic | Select-String '^package:')) {throw 'Missing com.netease.cloudmusic'}
    [IO.File]::WriteAllText($marker,'1',$utf8)
    Write-Warning 'Native Music is experimental. Both official 9.6.43 ARM builds crash on the tested Android 11 image.'
} elseif (Test-Path -LiteralPath $marker -PathType Leaf) {
    Remove-Item -LiteralPath $marker
}
[IO.File]::WriteAllText("$larp\phone-android.txt",$root,$utf8)
Write-Output 'Android desktop configured. Restart the game after installing the DLL.'
} finally {
    foreach ($key in $saved.Keys) { [Environment]::SetEnvironmentVariable($key,$saved[$key]) }
}
