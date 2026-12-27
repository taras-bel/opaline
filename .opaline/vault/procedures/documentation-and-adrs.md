---
type: procedure
tags:
- documentation
- adr
- drift
- knowledge-management
confidence: high
---

# Documentation & ADRs (addyosmani)

Источник: addyosmani/agent-skills documentation-and-adrs.

## Когда писать

Специфические решения, не obvious-код: фреймворк/база/аутентификация, API-архитектура, build/hosting, решение, дорогое для отката. НЕ для obvious кода, не restate кода, не throwaway-прототипы.

## ADR

- Формат по существующей конвенции репо (папка, расширение, нумерация, заголовки) — СНАЧАЛА проверить существующие ADR; только если нет конвенции — дефолт `docs/decisions/ADR-###.md`
- Status: Proposed → Accepted → Superseded by ADR-XXX | Deprecated. Старые НЕ удалять.
- Наполнение: Context (требования, ограничения), Decision, Alternatives Considered (все, с Pros/Cons + причина отказа), Consequences (включая риски и что команда изучит)

## Комментарии

- Писать **why**, не what. НЕ для self-explanatory, НЕ TODO (просто сделать), НЕ закомментированный код (git history)
- Документировать known gotchas со ссылкой на ADR

## API-доки

Инлайн с типами (param/returns/throws/example), OpenAPI для REST, Readme: quick start, команды, архитектура + ссылка на ADR, contributing

## Доки для агентов

CLAUDE.md, spec-файлы, ADR, inline gotchas — agents re-decide без этого

## Дрифт документации (ключевая техника)

Сталость определять через `git log` на пути кода и документа, НЕ через уверенность в тексте. Shell-чек сравнивает коммиты: code/doc одинаковы → current; doc является preком code → stale; иначе — не определимо. Шаллоу-клон = риск ложного «current». Штатный вывод: «can't tell», никогда не врать.

## Common rationalizations → reality

«Код самодокументирован» → код показывает what, не why/альтернативы/ограничения; «Напишем когда API стабилизируется» → API стабилизируется быстрее если документировать; «Никто не читает» → агенты читают; будущий вы читаете; «ADR это оверхед» → 10 мин предотвращают 2-часовые дебаты через полгода; «Комментарии устаревают» → комментарии why стабильны, what — нет.

## Red flags

Архитектурные решения без rationale; публичные API без доков; readme без how-to; закомментированный код; TODO неделями; geen ADR в проекте с архитектурой; док restates код; переписанный ченджлог; «current» когда порядок коммитов не определим.

## Перед «готово»

ADR на все значимые решения; readme с quick start/команды/архитектура; параметры и возвраты у публичных API; gotchas инлайн; нет закомментированного кода; CLAUDE.md актуален; ченджлог дописывается не переписывается; неопределимое дрифт = «can't tell».

Связано: [[procedures/systematic-debugging]] (стоп при неопределённости), [[lessons/verification-before-completion]] (не врать о статусе дока), [[project-notes/skill-sources-catalog]] (addyosmani каталог)