---
type: procedure
tags:
- browser
- tools
- verification
- web
confidence: high
---

# Browser-инструменты opaline (browser_fetch / screenshot / eval)

У opaline ЕСТЬ браузерный доступ — используй вместо устаревшего «браузера нет, только curl».

## Три инструмента

| Инструмент | Что делает | Когда |
|---|---|---|
| `browser_fetch(url)` | Рендерит страницу в реальном headless-браузере (JS исполняется, SPA гидрируются), возвращает markdown/text/html/links | Чтение веб-страниц, документации, SPA, проверка dev-сервера UI. Для бинарников/API — `curl` через shell |
| `browser_screenshot(url)` | PNG-скриншот отрендеренной страницы (картинка попадает в evidence index) | УВИДЕТЬ UI дев-сервера, а не гадать. Использовать после старта dev-сервера для верификации рендера |
| `browser_eval(url, script)` | Фетчит страницу и выполняет JS в settled-странице: `document.title`, DOM-запросы, чтение форм, localStorage. Возвращает JSON | Инспекция DOM/состояния страницы |
| параметр `wait` | Дополнительные секунды settle для тяжёлых SPA | Когда контент подгружается асинхронно |

## Правила

- `browser_fetch` — для ОТРЕНДЕРЕННЫХ страниц; бинарные ресурсы и чистые API — через `curl`
- Скриншот после запуска dev-сервера — обязательная верификация, что UI реально рендерится (evidence перед claim, см. [[lessons/verification-before-completion]])
- `browser_eval` — НЕ для глубокой многошаговой автоматизации (пока не его слайс); для флоу с кликами — playwright и ко
- В связке с [[procedures/systematic-debugging]]: headless-браузер с ассертами — способ №4 построить feedback loop для UI-багов

## GitHub-исследования

Для GitHub API `curl` всё ещё предпочтительнее (JSON проще парсить), но для страниц без API (документация, блоги, rendered README со скриптами) — `browser_fetch`.