# Сторонние компоненты

Исходники исследованных проектов не скопированы. Точные версии зависимостей фиксирует Cargo.lock. Список относится к зависимостям и артефактам MVP, исследованные лицензии перечислены в RESEARCH.md.

| Компонент | Условия |
| --- | --- |
| eframe, egui и входящие шрифты | eframe/egui MIT OR Apache-2.0. Уведомления встроенных шрифтов приведены в портативной поставке. |
| sysinfo, winreg | MIT |
| csv | Unlicense OR MIT |
| serde, serde_json, tempfile, wmi, keyvalues-parser | MIT OR Apache-2.0 |
| windows-sys | MIT OR Apache-2.0 |
| PresentMon CLI 2.6.0 x64 | Отдельный официальный EXE. MIT, Copyright Intel Corporation. Лицензия и сторонние уведомления из тега v2.6.0 вложены в портативную поставку. [Релиз](https://github.com/GameTechDev/PresentMon/releases/tag/v2.6.0) |

Официальный SHA-256 EXE PresentMon 2.6.0 x64 из GitHub Release API: `b2a706bc6ad475749e3b7e3409263aa1e6906d45bdcf993f6dbc0f660188f1af`.

Интерфейс использует установленные в Windows шрифты Segoe UI и Segoe UI Semibold, если их файлы доступны. Эти шрифты не входят в ZIP. В остальных случаях используются встроенные шрифты egui.

Обновлятор использует системный Windows PowerShell. Доступ к приватному репозиторию проходит через установленный пользователем [GitHub CLI](https://cli.github.com/). Пакет FrameCore содержит собственные сценарии обновления, а GitHub CLI устанавливается отдельно.

Фоновые правила используют системные API Windows для чтения и смены класса приоритета. Реализация FrameCore написана самостоятельно. [SetPriorityClass](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setpriorityclass)

OneDrive, Dropbox и Google Drive упомянуты в правилах определения установленных приложений. Их программы и библиотеки в поставку FrameCore не входят.

Razer Cortex и LeanFPS указаны как режимы сравнительного замера. Их компоненты не входят в пакет FrameCore.

Chrome, Яндекс Браузер, Edge, Firefox и Brave упомянуты в правилах фонового приоритета. Компоненты браузеров в поставку не входят. В эксперименте с памятью используется отдельное обращение к системному API Windows. Исходники LeanFPS, Mem Reduct и MemClean не перенесены.

В 0.6.14 перестроены панели запуска Booster и замеров. Версия PresentMon и состав сторонних компонентов сохранены.

В 0.6.15 используются системные API Windows для EcoQoS. Форматы локальных данных установок сопоставлены с PlayniteExtensions и LeanFPS. Исходники этих проектов не включались. [Windows EcoQoS](https://learn.microsoft.com/en-us/windows/win32/procthread/quality-of-service) · [PlayniteExtensions](https://github.com/JosefNemec/PlayniteExtensions) · [LeanFPS](https://github.com/Jamailar/leanfps)

В 0.6.16 понижение приоритета памяти использует системный API Windows ProcessMemoryPriority. Поставка не включает дополнительные утилиты или очистители. [SetProcessInformation](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setprocessinformation)

В 0.6.17 сведения sysinfo и WMI снимаются по явной команде на вкладке «Система». LeanFPS остаётся исследовательским ориентиром. Его код и компоненты Razer Cortex в поставку не входят.

В 0.6.18 штатным закрытием и повторным запуском приложений управляет встроенный Windows Restart Manager, а состоянием Windows Search — диспетчер служб Windows. [Restart Manager](https://learn.microsoft.com/en-us/windows/win32/rstmgr/about-restart-manager) · [Управление службами](https://learn.microsoft.com/en-us/windows/win32/services/stopping-a-service)

В 0.6.19 готовый профиль использует те же системные интерфейсы и проверяет привилегию текущего процесса для очистки RAM. Состав сторонних компонентов остался прежним.

В 0.6.20 автоматический контроль фоновой нагрузки читает счётчики времени процесса Win32 GetProcessTimes. Состав сторонних компонентов остался прежним. [GetProcessTimes](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesstimes)


## LeanFPS

В 0.7.0 таблица жанров по имени EXE подготовлена по данным [Jamailar/LeanFPS](https://github.com/Jamailar/leanfps/tree/55f2f5703e4540d42f082ebdd0925d45cf7aa2ff) под MIT. Текст лицензии сохранён в `crates/desktop/data/LEANFPS-LICENSE.txt` и приложен к Windows-архиву. MemClean, Mem Reduct, BleachBit и WinUtil использованы как источники для изучения подходов. Их исполняемые файлы в поставку не входят.

В 0.8.0 для пользовательского экспорта используется Rust zip 4.6.1 (MIT). Лицензия приложена в licenses/zip.
