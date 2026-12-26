[English](../../CONTRIBUTING.md) | [Português](./README.pt-BR.md) | **Español** | [Русский](./README.ru.md) | [中文](./README.zh-CN.md) | [日本語](./README.ja.md)

# Contribuir

¡Gracias por querer contribuir a Morpheus! Este documento explica cómo montar
el entorno de desarrollo y cómo proponer cambios o nuevas funcionalidades.

## Configuración del workspace

1. Clona el repositorio:

   ```sh
   git clone https://github.com/aidreamy/morpheus
   cd morpheus
   ```

2. Necesitas una toolchain de Rust reciente (edition 2024) y, para la GUI, las
   dependencias de sistema de GPUI.

3. Build por defecto (TUI + herramientas del agente):

   ```sh
   cargo build
   cargo run --bin morpheus
   ```

Las dependencias de compilación para Linux se enumeran en el [flujo de publicación](../../.github/workflows/release.yml).

## Builds y features

El proyecto usa features de Cargo para mantener ligero el binario por defecto.
Activa solo lo que necesites para la tarea en cuestión:

| Feature | Qué habilita | Cómo usarla |
| ------- | ------------ | ----------- |
| `gui` | Interfaz gráfica (GPUI), binario `morpheus-gui` | `cargo run --features gui --bin morpheus-gui` |
| `onnx` | Motor de decisión ONNX (`morpheus-decisiond`) | `cargo build --features onnx --bin morpheus-decisiond` |
| `speak` | Salida de voz local (Kokoro), daemon `morpheus-ttsd` | `cargo build --features speak --bin morpheus-ttsd` |
| `listen` | Entrada de voz (STT sin conexión), daemon `morpheus-sttd` | `cargo build --features listen --bin morpheus-sttd` |
| `speak-phonemize` | Fonemización avanzada para `speak` (pt-BR, es, fr...) | `cargo run --features speak-phonemize --bin speak` |
| `embed` / `fastembed` | Retrieval local (RAG) | `cargo build --features embed` / `cargo build --features fastembed` |
| `lancedb` / `cloud` | Backends del recall | `cargo build --features lancedb` / `cargo build --features cloud` |

> [!NOTE]
> La feature `embed` se implementó al inicio del proyecto, pero se usa y prueba
> poco. Se creó con fines didácticos; creo que el RAG no es tan útil hoy como
> antes, pero si aún ves la necesidad, no dudes en solicitar una mejora o
> mejorarla por tu cuenta.

Usa `cargo run --bin morpheus -- whatsapp` para acceder a WhatsApp.
Ejecuta `cargo run --bin highlight-demo` para ver ejemplos de resaltado de sintaxis.

Ejecuta las pruebas pertinentes para el cambio.

```sh
cargo test -p morpheus-tools --lib fs::
cargo test --bin morpheus
```

## Cómo proponer cambios

Abre una incidencia o un PR directamente para correcciones de errores,
mantenimiento, refactorizaciones, ajustes de UI/UX, mejoras de rendimiento y
documentación. Al informar de un error, indica la versión o el commit de Morpheus,
el sistema operativo, la interfaz o el harness afectado y los pasos para
reproducirlo. Describe el comportamiento esperado y el observado.

Para proponer una nueva función, añade una breve descripción al
[plan de trabajo](../../ROADMAP.md), en una temporada adecuada o en una fase
propia. Explica el problema, el alcance propuesto y cómo validarías el cambio.
Abre un PR con la propuesta y comienza a implementarla cuando se acepte.

## Convenciones

- Sigue [AGENTS.md](../../AGENTS.md) para el formato de los commits.
  Usa `tipo(ámbito)` con un ámbito existente. Omite el ámbito solo cuando el
  cambio tenga dos o más ámbitos relevantes, por ejemplo código de dos áreas
  sin relación. La documentación no cuenta como segundo ámbito cuando
  describe el trabajo del ámbito principal: un ADR, una página de uso o una
  entrada de changelog escrita para ese trabajo conserva el ámbito, como en
  `feat(server): ...`. Omite el ámbito cuando la documentación sea un cambio
  aparte, por ejemplo la corrección de una página de otra área. Redacta el
  cuerpo en prosa.
- Sigue los patrones del módulo que estás modificando.
- Limita cada PR a un objetivo. Explica por qué hace falta el cambio e indica
  las comprobaciones que has realizado.
- Elimina secretos, tokens y claves de API de los commits, registros y capturas.
