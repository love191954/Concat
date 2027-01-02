@echo off
chcp 65001 >nul
setlocal EnableExtensions
set "ROOT=%~dp0"
set "APPDIR=%ROOT%app"
set "EXE=%APPDIR%\concat.exe"
set "PORTABLE=%APPDIR%\portable"
set "SETTINGS=%PORTABLE%\settings.json"

rem app and app\portable must be real directories, not junctions/symlinks.
set "APP_ATTR="
for %%D in ("%APPDIR%") do set "APP_ATTR=%%~aD"
if not defined APP_ATTR goto missing
if /i not "%APP_ATTR:~0,1%"=="d" goto missing
if not "%APP_ATTR:l=%"=="%APP_ATTR%" goto external
set "PORTABLE_ATTR="
for %%D in ("%PORTABLE%") do set "PORTABLE_ATTR=%%~aD"
if not defined PORTABLE_ATTR goto missing
if /i not "%PORTABLE_ATTR:~0,1%"=="d" goto missing
if not "%PORTABLE_ATTR:l=%"=="%PORTABLE_ATTR%" goto external

rem Required program and runtime files; missing settings stops without writing.
if not exist "%EXE%" goto missing
for %%F in (avcodec-62.dll avfilter-11.dll avformat-62.dll avutil-60.dll swresample-6.dll swscale-9.dll DirectML.dll) do (
  if not exist "%APPDIR%\%%F" goto missing
)
if not exist "%SETTINGS%" goto nosettings

rem Write probe: random unique name, CreateNew handles collisions without
rem deleting another file; only the file this probe created is removed.
set "PROBE_EXIT=0"
powershell.exe -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "$ErrorActionPreference='Stop'; $d=$env:PORTABLE; $p=$null; $made=$false; for($i=0; $i -lt 4; $i++){ $c=Join-Path $d ('test06-probe-'+[guid]::NewGuid().ToString('N')+'.tmp'); if(Test-Path -LiteralPath $c){ continue }; $p=$c; break }; if($null -eq $p){ exit 4 }; try { $fs=[IO.File]::Open($p,[IO.FileMode]::CreateNew,[IO.FileAccess]::Write,[IO.FileShare]::None); $made=$true; try { $fs.WriteByte(120) } finally { $fs.Dispose() }; if(Test-Path -LiteralPath $p){ Remove-Item -LiteralPath $p -Force -ErrorAction Stop }; if(Test-Path -LiteralPath $p){ exit 5 }; exit 0 } catch { if($made -and (Test-Path -LiteralPath $p)){ Remove-Item -LiteralPath $p -Force -ErrorAction SilentlyContinue }; exit 3 }"
set "PROBE_EXIT=%ERRORLEVEL%"
if not "%PROBE_EXIT%"=="0" goto nowrite

set "CONCAT_GPU=software"
start "" /D "%APPDIR%" "%EXE%" %*
if errorlevel 1 goto failed
endlocal
exit /b 0

:missing
echo.
echo [TEST-06] 无法启动：缺少 concat.exe、必要运行库，或 app / app\portable 不是真实文件夹。
echo 请完整解压便携包后再双击入口，不要只拖出 exe，也不要把程序目录放到链接/联接里。
echo.
pause
endlocal
exit /b 1

:external
echo.
echo [TEST-06] 无法启动：app 或 app\portable 是链接/联接，可能指向外部位置。
echo 请把整个便携包解压到普通本地文件夹后，从那里双击入口。
echo.
pause
endlocal
exit /b 1

:nosettings
echo.
echo [TEST-06] 无法启动：缺少 app\portable\settings.json。
echo 入口不会重写或补造旧设置；请恢复你备份的 settings.json 后再启动。
echo.
pause
endlocal
exit /b 1

:nowrite
echo.
echo [TEST-06] 无法启动：app\portable 目录不可写，无法确认便携数据能保存在本目录。
echo 请把整个文件夹复制到有写权限的普通本地目录再试；不要使用只读目录或链接位置。
echo.
pause
endlocal
exit /b 1

:failed
echo.
echo [TEST-06] 无法启动 Concat，请保留窗口或日志信息并稍后重试。
echo.
pause
endlocal
exit /b 1
