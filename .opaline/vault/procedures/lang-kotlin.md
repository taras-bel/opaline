---
type: procedure
tags:
- kotlin
- android
- compose
- kmp
- footguns
confidence: high
---

# Kotlin: официальные скиллы + footguns

Источники: Kotlin/kotlin-agent-skills (1.2k⭐, официальные JetBrains) + maxrave-dev/kotlin-footguns (3.5k⭐) — 228 ловушек.

## Официальные скиллы JetBrains (kotlin-agent-skills)

- **kotlin-tooling-java-to-kotlin**: дисциплинированная 4-шаговая конверсия Java→Kotlin со framework-awareness (Spring, Lombok, Hibernate, Jackson, Micronaut, Quarkus, Dagger/Hilt, RxJava, JUnit, Guice, Retrofit, Mockito). Step 0: скан импортов → детект фреймворков → грузить ТОЛЬКО релевантные референсы; 5 инвариантов на каждом шаге; git rename для истории; verify. Прямо применимо к нашей [[preferences/rewrite-policy]]
- kotlin-tooling-* : AGP9 migration, Gradle→Kotlin toolchain, CocoaPods→SPM, immutable-collections миграции, native build performance
- kotlin-backend-jpa-entity-mapping, kotlin-native-swift-export-migration

## kotlin-footguns: 228 ловушек, 10 областей

| Область | Ловушек | Покрытие |
|---|---|---|
| compose-screens | 32 | навигация, адаптивный layout, insets, пейджеры, шторки |
| compose-visuals | 36 | темы, градиенты, анимации, загрузка изображений, чарты |
| data-layer | 26 | миграции, NOT IN с NULL, LIKE-экранирование, порядок удалений, кэширование, пейджинг |
| desktop-and-build | 24 | JNA, бандлинг, подпись кода, R8, Gradle/CI релизы |
| engineering-method | 9 | **discriminating experiment сначала, читать build-логи снизу вверх, пустой actual = ненаписанный, аудит shared handles перед удалением фичи** |
| kmp-architecture | 25 | module splits, expect/actual, Koin/ViewModel scoping, version catalogs, erased overloads |
| media-playback | 33 | crossfade, audio focus, очереди, service lifecycle |
| remote-api | 17 | Ktor, defensive parsing, OK-ответы без данных, retry backoff, websockets, clock sync |
| state-and-background | 23 | StateFlow conflation, flatMapLatest, job lifecycles, WorkManager |
| webview | 3 | фризы на low-RAM, убитый renderer тянет приложение |

**footgun-scan** — tool-скилл: сканировать Kotlin/Compose diff на известные формы ловушек перед коммитом/ревью. Метапаттерн применим к любому языку: каталогизированные footguns + сканер диффов.

Связано: [[procedures/lang-java]] (JVM-родственник), [[procedures/review-incremental-cicd]]