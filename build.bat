@echo off
chcp 65001 >nul
cd /d "%~dp0"

echo [1/3] Проверка Rust и Cargo...
where cargo >nul 2>&1
if errorlevel 1 (
    echo [ОШИБКА] Rust не найден в PATH.
    echo Установите его командой:
    echo   winget install Rustlang.Rustup
    echo и перезапустите терминал.
    pause
    exit /b 1
)

echo [2/3] Проверка Tauri CLI...
if not exist "node_modules\.bin\tauri.cmd" (
    echo Устанавливаю @tauri-apps/cli...
    call npm install
    if errorlevel 1 (
        pause
        exit /b 1
    )
)

echo [3/3] Сборка Release EXE (первая сборка займёт 3-6 минут)...
call npm run build
if errorlevel 1 (
    echo.
    echo [ОШИБКА] Сборка не удалась. Убедитесь, что установлены Visual Studio C++ Build Tools (Desktop development with C++).
    pause
    exit /b 1
)

echo.
echo [ГОТОВО] Файл собран:
echo   %~dp0src-tauri\target\release\game-priority-booster.exe
copy /y "%~dp0src-tauri\target\release\game-priority-booster.exe" "%~dp0Приоритет Играм v2.exe" >nul
echo   Скопирован рядом как: %~dp0Приоритет Играм v2.exe
pause
