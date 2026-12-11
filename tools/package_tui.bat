@echo off
setlocal EnableExtensions DisableDelayedExpansion
chcp 65001 >nul
set "PYTHONUTF8=1"
set "PYTHONIOENCODING=utf-8"
title Imouto! Life Packager

set "ROOT=%~dp0.."
pushd "%ROOT%" >nul 2>nul
if errorlevel 1 (
    echo [ERROR] Failed to enter repository root: "%ROOT%"
    pause
    exit /b 2
)

set "HAS_NOPAUSE="
set "HAS_CLI_ARGS="
call :scan_args %*

set "SEL_KIND="
set "SEL_BIN="
set "RC=2"

setlocal EnableExtensions EnableDelayedExpansion
set "PY_VER_CHECK=import sys; raise SystemExit(0 if sys.version_info >= (3, 9) else 1)"
set "PY_PIL_CHECK=import sys, PIL; raise SystemExit(0 if sys.version_info >= (3, 9) else 1)"

if not defined PYTHON_BIN goto :find_pillow_python
set "CAND_PY=!PYTHON_BIN:"=!"
if "!CAND_PY!"=="" goto :find_pillow_python
set "CAND_EXT=!CAND_PY:~-4!"
if /i "!CAND_EXT!"==".bat" goto :check_python_bin_batch
if /i "!CAND_EXT!"==".cmd" goto :check_python_bin_batch
"!CAND_PY!" -c "!PY_VER_CHECK!" >nul 2>nul
if !errorlevel! neq 0 goto :find_pillow_python
for /f "delims=" %%P in ("!CAND_PY!") do (
    endlocal
    set "SEL_KIND=exe"
    set "SEL_BIN=%%~P"
)
goto :invoke

:check_python_bin_batch
call "!CAND_PY!" -c "!PY_VER_CHECK!" >nul 2>nul
if !errorlevel! neq 0 goto :find_pillow_python
for /f "delims=" %%P in ("!CAND_PY!") do (
    endlocal
    set "SEL_KIND=batch"
    set "SEL_BIN=%%~P"
)
goto :invoke

:find_pillow_python
py -3 -c "!PY_PIL_CHECK!" >nul 2>nul
if !errorlevel! equ 0 (
    endlocal
    set "SEL_KIND=py3"
    goto :invoke
)
python -c "!PY_PIL_CHECK!" >nul 2>nul
if !errorlevel! equ 0 (
    endlocal
    set "SEL_KIND=exe"
    set "SEL_BIN=python"
    goto :invoke
)
python3 -c "!PY_PIL_CHECK!" >nul 2>nul
if !errorlevel! equ 0 (
    endlocal
    set "SEL_KIND=exe"
    set "SEL_BIN=python3"
    goto :invoke
)

:find_any_python
py -3 -c "!PY_VER_CHECK!" >nul 2>nul
if !errorlevel! equ 0 (
    endlocal
    set "SEL_KIND=py3"
    goto :invoke
)
python -c "!PY_VER_CHECK!" >nul 2>nul
if !errorlevel! equ 0 (
    endlocal
    set "SEL_KIND=exe"
    set "SEL_BIN=python"
    goto :invoke
)
python3 -c "!PY_VER_CHECK!" >nul 2>nul
if !errorlevel! equ 0 (
    endlocal
    set "SEL_KIND=exe"
    set "SEL_BIN=python3"
    goto :invoke
)

endlocal
echo [ERROR] Python 3.9+ not found on PATH (Microsoft Store stubs are ignored).
echo         Install Python 3.9+ (preferably with Pillow) or set PYTHON_BIN.
set "RC=2"
goto :done

:invoke
if "%SEL_KIND%"=="py3" (
    py -3 "tools\package_tui.py" %*
) else if "%SEL_KIND%"=="batch" (
    call "%SEL_BIN%" "tools\package_tui.py" %*
) else (
    "%SEL_BIN%" "tools\package_tui.py" %*
)
set "RC=%ERRORLEVEL%"

:done
popd
if not defined HAS_NOPAUSE (
    if not "%RC%"=="0" (
        echo.
        pause
    ) else if defined HAS_CLI_ARGS (
        echo.
        pause
    )
)
exit /b %RC%

:scan_args
if "%~1"=="" exit /b 0
if /i "%~1"=="--no-pause" (
    set "HAS_NOPAUSE=1"
) else (
    set "HAS_CLI_ARGS=1"
)
shift
goto :scan_args
