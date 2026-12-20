---
type: procedure
tags:
- dotnet
- csharp
- fsharp
- xunit
- testing
- whitelist-language
confidence: high
---

# .NET / C# / F#: тестирование и качество (kevintsengtw/dotnet-testing-agent-skills)

Источник: kevintsengtw/dotnet-testing-agent-skills — 29 скиллов, iThome Iron Man winner, Anthropic-совместимые.

## Карта навыков тестирования .NET

**Фундамент**: unit-test-fundamentals, xunit-project-setup, test-naming-conventions, test-output-logging
**Mocking/данные**: nsubstitute-mocking, autofixture (basics/customization/nsubstitute-integration/bogus-integration), bogus-fake-data, test-data-builder-pattern, autodata-xunit-integration
**Ассерты**: awesome-assertions-guide (⚠️ у FluentAssertions 5.x протухшие имена API → CS1061; проверять по AwesomeAssertions), complex-object-comparison, fluentvalidation-testing
**Время/FS**: datetime-testing-timeprovider (`FakeTimeProvider` — однонаправленный, не сбрасывать между тестами в одном раннере!), filesystem-testing-abstractions
**Интеграция**: aspnet-integration-testing, webapi-integration-testing (таблица ассертов HTTP-статусов), testcontainers-database, testcontainers-nosql, aspire-testing (DatabaseManager — единственный инстанс), respawner (пересоздание на тест)
**Продвинутое**: tunit (fundamentals/advanced; decimal-параметры, Matrix-версии, OutputType), xunit-upgrade-guide, code-coverage-analysis, private-internal-testing

## Принципы (ложатся на наши процедуры)

- Testcontainers для реальных зависимостей в интеграционных тестах вместо моков БД — борьба с mock drift ([[procedures/spec-and-tdd]])
- TimeProvider/абстракции FS = seams на уровне платформы
- Тест-данные: AutoFixture+Bogus генерируют валидные случайные данные → property-flavoured тесты
- Покрытие анализируется по смыслу (не гнаться за %), см. [[procedures/constraint-driven-dev]]

## F#

Готового F#-скилла не нашлось → применяем общие принципы: [[lessons/engineering-bias]] + domain modeling через discriminated unions (аналог «невалидные состояния нерепрезентируемы» из [[procedures/lang-rust]]), Expecto/FsCheck для тестов (property-based). FsCheck — property-based testing, кратно усиливает edge-case покрытие для [[preferences/rewrite-policy]] портов.

Связано: [[procedures/spec-and-tdd]], [[lessons/tdd-iron-law]]