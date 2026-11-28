# Builds the "JBWhisper Avatar" camera (a Windows 11 virtual camera media
# source, based on smourier/VCamSample, MIT) and puts the DLL where the app
# bundles it: src-tauri/resources/avatar-camera/JBWhisperAvatarCamera.dll.
#
# Needs the Visual Studio 2022 Build Tools (MSVC v143) and the Windows 11 SDK.
# nuget.exe restores the two header-only packages (WIL, C++/WinRT; both MIT).
param(
    [string]$NuGet = $(if (Get-Command nuget -ErrorAction SilentlyContinue) { 'nuget' } else { 'E:\jbw-avatar-tools\nuget.exe' })
)
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$msbuild = & $vswhere -latest -products * -requires Microsoft.Component.MSBuild -find 'MSBuild\**\Bin\MSBuild.exe' | Select-Object -First 1
if (-not $msbuild) { throw 'MSBuild not found (Visual Studio Build Tools 2022)' }
$sdk = (Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\Include" -Directory | Where-Object { Test-Path "$($_.FullName)\um\mfvirtualcamera.h" } | Sort-Object Name | Select-Object -Last 1).Name
if (-not $sdk) { throw 'No Windows SDK with mfvirtualcamera.h (Windows 11 SDK)' }

& $NuGet restore "$here\src\packages.config" -PackagesDirectory "$here\packages" -NonInteractive | Out-Null
& $msbuild "$here\src\JBWhisperAvatarCamera.vcxproj" /p:Configuration=Release /p:Platform=x64 /p:PlatformToolset=v143 "/p:WindowsTargetPlatformVersion=$sdk" /m:2 /v:minimal /nologo
if ($LASTEXITCODE -ne 0) { throw "camera build failed ($LASTEXITCODE)" }

$dll = Get-ChildItem "$here\src\x64\Release" -Filter 'JBWhisperAvatarCamera.dll' | Select-Object -First 1
$target = Join-Path $here '..\..\src-tauri\resources\avatar-camera'
New-Item -ItemType Directory -Force $target | Out-Null
Copy-Item $dll.FullName (Join-Path $target 'JBWhisperAvatarCamera.dll') -Force
"camera DLL: $(Join-Path (Resolve-Path $target) 'JBWhisperAvatarCamera.dll') ($([math]::Round($dll.Length / 1KB)) KB)"
