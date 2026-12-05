@echo off
setlocal
cd /d "D:\CodexPlayground\GeminiBridge\GeminiBridge-main"

echo Starting GeminiBridge...
node node_modules\@tauri-apps\cli\tauri.js dev
set "RESULT=%ERRORLEVEL%"
if not "%RESULT%"=="0" pause
exit /b %RESULT%
