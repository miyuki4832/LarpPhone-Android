#Requires -Version 5.1
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$SdkRoot,
    [Parameter(Mandatory)][string]$LarpRoot,
    [Parameter(Mandatory)][string]$Apk,
    [switch]$StartOnly
)
$ErrorActionPreference='Stop'
$root=(Resolve-Path -LiteralPath $SdkRoot).Path
$larp=(Resolve-Path -LiteralPath $LarpRoot).Path
$apkPath=(Resolve-Path -LiteralPath $Apk).Path
if (!(Test-Path -LiteralPath "$larp\bin\larp.exe")) {throw 'Select the Larp directory containing bin\larp.exe.'}
$adb=Join-Path $root 'platform-tools\adb.exe'
$emu=Join-Path $root 'emulator\emulator.exe'
$prop=Join-Path $root 'system-images\android-30\google_apis\x86_64\build.prop'
foreach ($required in $adb,$emu,$prop) {if (!(Test-Path -LiteralPath $required)){ throw "Missing SDK component $required" }}
if (!(Select-String -LiteralPath $prop -Pattern '^ro\.product\.cpu\.abilist=.*armeabi-v7a')) { throw 'Need Android 11 Google APIs x86_64 with ARM support.' }
$env:ANDROID_HOME=$root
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
@("avd.ini.encoding=UTF-8","path=$avd","target=android-30") | Set-Content -LiteralPath "$root\avd\LarpPhone11.ini" -Encoding UTF8
@'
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
hw.ramSize=1536
hw.gpu.enabled=yes
hw.gpu.mode=swiftshader_indirect
hw.keyboard=yes
hw.audioInput=no
hw.camera.back=none
hw.camera.front=none
hw.sdCard=no
hw.gps=no
disk.dataPartition.size=2304M
skin.dynamic=yes
skin.name=432x768
skin.path=432x768
fastboot.forceColdBoot=yes
'@|Set-Content -LiteralPath "$avd\config.ini" -Encoding UTF8
}
$serial='emulator-5576'
& $adb start-server
if ($LASTEXITCODE -ne 0) {throw 'Cannot start ADB'}
if (!(& $adb devices | Select-String -Pattern '^emulator-5576\s')) {
    $options=@('-avd','LarpPhone11','-port','5576','-no-window','-no-snapshot','-no-boot-anim','-gpu','swiftshader_indirect','-accel','off','-cores','2','-memory','1536')
    $process=Start-Process -FilePath $emu -WorkingDirectory $root -WindowStyle Hidden -ArgumentList $options -PassThru -RedirectStandardOutput "$root\setup.log" -RedirectStandardError "$root\setup.err"
    Write-Output "Starting LarpPhone11, PID $($process.Id)"
}
if($StartOnly){return}
$deadline=(Get-Date).AddMinutes(15)
do {
    Start-Sleep -Seconds 4
    if ($process -and $process.HasExited -and $process.ExitCode) {throw "Android Emulator exited. Check $root\setup.log and setup.err."}
    $boot=(& $adb -s $serial shell getprop sys.boot_completed 2>$null)
} until ($boot -eq '1' -or (Get-Date) -gt $deadline)
if($boot -ne '1'){throw 'Emulator boot timed out'}
if ((& $adb -s $serial emu avd name | Select-Object -First 1) -ne 'LarpPhone11') {throw 'Refusing a different emulator'}
& $adb -s $serial shell getprop ro.product.cpu.abilist
& $adb -s $serial install -r $apkPath
if($LASTEXITCODE -ne 0 -or !(& $adb -s $serial shell pm path com.netease.cloudmusic | Select-String '^package:')) {throw 'Could not install NetEase Cloud Music'}
[IO.File]::WriteAllText("$larp\phone-android.txt",$root,[Text.UTF8Encoding]::new($false))
Write-Output 'Android support configured for NetEase Cloud Music. Restart the game to load the DLL.'
