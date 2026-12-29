# Приоритет Играм v2 — Rust + Tauri 2

Полностью переписанная версия утилиты **Приоритет Играм** с современным тёмным интерфейсом и лёгким нативным бэкендом на Rust (прямые Win32 API без Python, `pywin32`, `psutil` и `PyInstaller`).

> Исходная версия в `D:\Gemini\Приоритет_Играм` осталась нетронутой.

## Что нового в v2

- **Современный дизайн (Cyber-Slate):** безрамочная тёмная шапка, боковая навигация, кольцевой индикатор ОЗУ, живые спарклайны CPU/GPU/пинга, карточки игр с иконками из `.exe`, сегментированные переключатели правил, полосы заполнения кэшей, плавные тумблеры и toast-уведомления.
- **Настоящая лёгкость в фоне:** при закрытии/сворачивании в трей окно WebView2 **полностью уничтожается** и освобождает память — во время игры работает только лёгкий Rust-процесс.
- **Нативный Win32-движок (`src-tauri/src/win_ffi.rs`, `win_engine.rs`):**
  - Приоритеты процессов и `EcoQoS` (Efficiency Mode)
  - Безопасная заморозка/разморозка (`NtSuspendProcess` / `NtResumeProcess`)
  - Сжатие `Working Set` фоновых процессов (`EmptyWorkingSet`)
  - Чтение частоты и типа ОЗУ напрямую из **SMBIOS Type 17** (без COM/WMI)
  - Загрузка CPU (`GetSystemTimes`) и GPU 3D (`PDH`)
  - Сетевой TCP-пинг и автоопределение пинга Atlas (`GetExtendedTcpTable`)
  - Очистка `%TEMP%`, кэша Steam `htmlcache`, шейдеров AMD (`DxCache` / `DxcCache`), `D3DSCache` и Корзины
  - Поиск `.exe` игр (запущенные процессы, манифесты Epic Games, библиотеки Steam) и извлечение иконок в PNG
  - Глобальная горячая клавиша (`RegisterHotKey`), автозапуск (`HKCU Run`), аварийное восстановление (`recovery_state.json`)
  - Полная совместимость с `config.json` от v1 (уже скопирован в папку проекта)

## Как собрать `.exe`

### 1. Установить зависимости сборки (один раз)
На этом ПК уже есть `Node.js` и `WebView2 Runtime`, не хватает только **Rust** и **Visual Studio C++ Build Tools**:

```powershell
winget install Rustlang.Rustup
winget install Microsoft.VisualStudio.2022.BuildTools --override "--quiet --wait --norestart --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
```

После установки **откройте новый терминал** (чтобы обновился `PATH`).

### 2. Собрать проект
Запустите двойным кликом **`build.bat`** — он поставит `@tauri-apps/cli`, соберёт релизный бинарник и положит готовый файл рядом как:

```
D:\Gemini\Приоритет_Играм_v2\Приоритет Играм v2.exe
```

*(Интерфейс `ui/index.html` можно также открыть напрямую в браузере для быстрого предпросмотра — в нём встроен демо-режим.)*

## Структура проекта

- `ui/` — фронтенд (`index.html`, `styles.css`, `app.js`, без лишних сборщиков и `node_modules` в рантайме)
- `src-tauri/src/win_ffi.rs` — прямые FFI-объявления Win32 / ntdll / psapi / pdh / shell32 / gdi32 / advapi32 / iphlpapi
- `src-tauri/src/win_engine.rs` — системные функции, телеметрия, очистка кэшей, иконки, трей-рендерер, хоткеи
- `src-tauri/src/core.rs` — `GameBoosterController` (автодетект, правила, откат, восстановление)
- `src-tauri/src/config.rs` — чтение/запись `config.json` и `recovery_state.json`
- `src-tauri/src/lib.rs` — инициализация Tauri 2, трей, выгрузка окна в трей и IPC-команды
