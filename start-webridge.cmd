@echo off
setlocal
cd /d "D:\CodexPlayground\WeBridge\WeBridge-main"

echo Starting WeBridge...
node node_modules\@tauri-apps\cli\tauri.js dev
set "RESULT=%ERRORLEVEL%"
if not "%RESULT%"=="0" pause
exit /b %RESULT%
