@echo off
chcp 65001 >nul
setlocal EnableDelayedExpansion

set "PROJECT_DIR=%~dp0"
if "%PROJECT_DIR:~-1%"=="\" set "PROJECT_DIR=%PROJECT_DIR:~0,-1%"
cd /d "%PROJECT_DIR%"

set "SKIP_TESTS=0"
set "SKIP_BUILD_EXE=0"

:parse_args
if "%~1"=="" goto args_done
if /i "%~1"=="--skip-tests" set "SKIP_TESTS=1"
if /i "%~1"=="--no-exe" set "SKIP_BUILD_EXE=1"
shift
goto parse_args
:args_done

echo ============================================================
echo   Gemini Web Bridge - One-Click Build
echo   Dir: %PROJECT_DIR%
echo ============================================================

where node >nul 2>nul
if errorlevel 1 (
  echo [ERROR] Node.js not found in PATH.
  goto fail
)

where npm >nul 2>nul
if errorlevel 1 (
  echo [ERROR] npm not found in PATH.
  goto fail
)

where cargo >nul 2>nul
if errorlevel 1 (
  echo [ERROR] cargo not found in PATH.
  goto fail
)

if not exist "node_modules\typescript\bin\tsc" (
  echo.
  echo [STEP] Installing frontend dependencies ^(npm ci^)...
  call npm ci
  if errorlevel 1 (
    echo [ERROR] npm ci failed.
    goto fail
  )
)

if "%SKIP_TESTS%"=="0" (
  echo.
  echo [STEP] Running frontend unit tests...
  call npm test -- --run
  if errorlevel 1 (
    echo [ERROR] Frontend unit tests failed.
    goto fail
  )

  echo.
  echo [STEP] Running Rust web_bridge unit tests...
  cargo test --manifest-path src-tauri\Cargo.toml --lib web_bridge -- --quiet
  if errorlevel 1 (
    echo [ERROR] Rust web_bridge tests failed.
    goto fail
  )
) else (
  echo [INFO] Skipping tests ^(--skip-tests^).
)

echo.
echo [STEP] Running TypeScript + Vite build...
call npm run build
if errorlevel 1 (
  echo [ERROR] Frontend build failed.
  goto fail
)

if "%SKIP_BUILD_EXE%"=="0" (
  echo.
  echo [STEP] Building portable EXE ^(npm run build:exe^)...
  call npm run build:exe
  if errorlevel 1 (
    echo [ERROR] Portable EXE build failed.
    goto fail
  )
) else (
  echo [INFO] Skipping portable EXE build ^(--no-exe^).
)

echo.
echo ============================================================
echo   [SUCCESS] Build pipeline finished.
if "%SKIP_BUILD_EXE%"=="0" (
  echo   Portable EXE: %PROJECT_DIR%\..\Portable\GeminiWebBridge.exe
)
echo ============================================================
if not defined NO_PAUSE pause
exit /b 0

:fail
echo.
echo ============================================================
echo   [FAILED] Build aborted. Check the error output above.
echo ============================================================
if not defined NO_PAUSE pause
exit /b 1
