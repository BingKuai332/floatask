@echo off
setlocal DisableDelayedExpansion
if not defined FLOATASK_USER_DATA set "FLOATASK_USER_DATA=%~dp0userdata"
set "FLOATASK_EXE=%~dp0FloatAsk-WebView2-x64-native.exe"
if not exist "%FLOATASK_EXE%" set "FLOATASK_EXE=%~dp0target\release\floatask-webview.exe"
if not exist "%FLOATASK_EXE%" (
  echo Build the Rust WebView2 host first. See README.md.
  exit /b 1
)
start "" "%FLOATASK_EXE%" %*
