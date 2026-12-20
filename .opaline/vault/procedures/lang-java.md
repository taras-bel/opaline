---
type: procedure
tags:
- java
- jvm
- concurrency
- testing
- profiling
- junit
confidence: high
---

# Java: concurrency, тестирование, профилирование (jabrena/plinth)

Источник: jabrena/plinth (470⭐) — ~100 скиллов для Java enterprise SDLC: Maven, OOD, concurrency, testing, refactoring, profiling, Spring/Quarkus/Micronaut, observability, hexagonal arch, регуляторика (EU AI Act, GDPR, DORA).

## Блокирующий констрейнт (все скиллы plinth)

`mvn compile` ДО любых правок — компиляция не проходит = СТОП, блокирующее условие. После изменений — `mvn clean verify`. (Резонирует с [[lessons/verification-before-completion]].)

## Concurrency (125)

- Фундамент: `ConcurrentHashMap`, `Atomic*`, `ReentrantLock`, `ReadWriteLock`, Java Memory Model
- `ExecutorService`: sizing, keep-alive, **bounded queues**, rejection policies, graceful shutdown
- `CompletableFuture`: `thenApply`/`thenCompose`/`exceptionally`/`orTimeout`
- **Виртуальные потоки** (`Executors.newVirtualThreadPerTaskExecutor()`) для I/O-bound; Structured Concurrency (`StructuredTaskScope`); `ScopedValue` ВМЕСТО `ThreadLocal`
- Cooperative cancellation + `InterruptedException`-дисциплина
- Backpressure: bounded queues + `CallerRunsPolicy`
- Deadlock: глобальный порядок локов + `tryLock` с таймаутами
- Virtual-thread pinning: детект через JFR `VirtualThreadPinned`
- Наблюдаемость: именованные потоки + `UncaughtExceptionHandler`
- Fit-for-purpose: `LongAdder`, `CopyOnWriteArrayList`, `StampedLock`, `Semaphore`, `CountDownLatch`, `Phaser`

## Unit-тестирование (131)

- JUnit 5: `@Test`, `@Nested`, `@ParameterizedTest` (`@ValueSource`/`@CsvSource`/`@MethodSource`), `@DisplayName`
- AssertJ fluent assertions: `assertThat`, `assertThatThrownBy`
- Given-When-Then структура, один тест — одна ответственность, независимость тестов
- Mockito: `@Mock`, `@InjectMocks`, `MockitoExtension`
- **Принципы покрытия**: RIGHT-BICEP, A-TRIP, CORRECT (boundary conditions)
- JSpecify null-safety: `@NullMarked`, `@Nullable`
- Анти-паттерны: reflection-тесты, shared state, hard-coded значения, тестирование деталей реализации (см. [[procedures/spec-and-tdd]])
- Покрытие JaCoCo — по смыслу, не за процентом

## Профилирование (161-164, четырёхшаговый workflow)

Detect → Analyze → Refactor → Verify. async-profiler v4.x (trusted preinstalled, НЕ качать бинарники рантаймом — supply chain!), JFR с Java 25 (JEP 518 Cooperative Sampling, JEP 520 Method Timing). Режимы: CPU, memory, lock, GC, I/O. Флеймграфы + JFR-записи с таймстампами. Директории: `profiler/scripts|results|current`.

## Прочее в plinth

Maven best-practices (110-114), data-oriented programming (144), high-perf refactoring (145), JMeter/Gatling (151-152), observability: logging/Micrometer/OpenTelemetry (181-183), hexagonal architecture (707), fuzzing (703), feature toggles (057), parallel change (055).

Связано: [[procedures/lang-dotnet]] (параллельные практики JVM/.NET), [[procedures/performance-optimization]]