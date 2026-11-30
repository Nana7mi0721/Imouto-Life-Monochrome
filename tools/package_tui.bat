@echo off
setlocal EnableExtensions
chcp 65001 >nul
set "PYTHONUTF8=1"
set "ROOT=%~dp0.."
pushd "%ROOT%" >nul 2>nul
if errorlevel 1 (
    echo [ERROR] Cannot enter repository root: %ROOT%
    pause
    exit /b 1
)

set "PY="
set "PY_ARGS="
if defined PYTHON_BIN (
    set "PY=%PYTHON_BIN%"
) else (
    where py >nul 2>nul
    if not errorlevel 1 (
        set "PY=py"
        set "PY_ARGS=-3"
    ) else (
        where python >nul 2>nul
        if not errorlevel 1 set "PY=python"
    )
)
if not defined PY (
    echo [ERROR] Python 3 not found on PATH.
    echo         Install Python 3.9+ or set PYTHON_BIN to python.exe.
    popd
    pause
    exit /b 2
)
"%PY%" %PY_ARGS% -c "import sys; raise SystemExit(0 if sys.version_info >= (3, 9) else 1)" >nul 2>nul
if errorlevel 1 (
    echo [ERROR] Python 3.9 or newer is required.
    echo         Selected: %PY% %PY_ARGS%
    popd
    pause
    exit /b 2
)

"%PY%" %PY_ARGS% "tools\package_tui.py" %*
set "RC=%ERRORLEVEL%"
popd

rem Pause for double-click use, unless the caller passed --no-pause.
set "NOPAUSE="
:parse_args
if "%~1"=="" goto after_args
if /I "%~1"=="--no-pause" set "NOPAUSE=1"
shift
goto parse_args
:after_args
if not defined NOPAUSE (
    echo.
    pause
)
exit /b %RC%
