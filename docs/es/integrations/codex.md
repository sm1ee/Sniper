# Uso de Sniper desde Codex

[English](../../integrations/codex.md) · [한국어](../../ko/integrations/codex.md) · [日本語](../../ja/integrations/codex.md) · [简体中文](../../zh-cn/integrations/codex.md) · **Español**

Sniper incluye una skill para Codex, `sniper-operator`, que enseña a Codex a
controlar una instancia activa de Sniper mediante `sniper-cli`, una CLI en JSON,
en lugar de usar la interfaz de escritorio. Para Claude Code consulta
[claude-code.md](claude-code.md); las
[diferencias](#where-codex-and-claude-code-differ) están al final.

## Instalar la skill

```bash
sniper-cli skills install --codex --dry-run
sniper-cli skills install --codex --yes
```

El dry run solo muestra el plan; `--yes` escribe la skill e imprime su ruta. La
skill va a `$CODEX_HOME/skills` cuando `CODEX_HOME` está definida y no está
vacía, o a `~/.codex/skills` en caso contrario. `--codex-dir` sobrescribe ambas.

El archivo instalado es una copia de la plantilla incrustada en el binario. La
aplicación de escritorio sobrescribe la copia de la carpeta por defecto en cada
arranque, así que sigue las actualizaciones de Sniper y pierde cambios locales.
Una copia instalada con `--codex-dir` no se actualiza; vuelve a instalarla tras
actualizar Sniper. Cuando `SNIPER_INSTALL_AGENT_SKILLS` es `1`, `true` o `yes`,
la aplicación de escritorio también instala la skill donde falte.

### Sin Sniper: npx skills

La CLI [skills](https://github.com/vercel-labs/skills) instala el mismo archivo
desde este repositorio sin tener Sniper en el equipo:

```bash
npx skills add sm1ee/Sniper -g
```

Así la skill queda en `~/.agents/skills`, que Codex lee, y no en
`~/.codex/skills`, de modo que `sniper-cli skills status --codex` no la ve.
`npx skills update -g` la actualiza. Instalarla de las dos formas deja a Codex
con dos skills del mismo nombre; conserva solo una.

## Apuntar la CLI a la instancia correcta

Sin `--api` ni `SNIPER_API_ADDR`, `sniper-cli` localiza una instancia a través
de su directorio de datos, `~/.sniper` por defecto: la sesión abierta en la
aplicación de escritorio. Para controlar una instancia de pruebas, fija su
dirección:

```bash
export SNIPER_API_ADDR=http://127.0.0.1:23001
```

La CLI no recurre a la detección automática si ya fijaste una dirección. Si lo
que escucha allí no es Sniper, el comando falla con `API_UNAVAILABLE` y código
de salida `6`.

Códigos de salida: `0` éxito, `1` error de CLI, `2` entrada inválida, `5` error
4xx de la API (como un ID de registro inexistente), `6` la API no responde o
devolvió 5xx. El código `2` más frecuente para un agente es
`CONFIRMATION_REQUIRED`, una escritura ejecutada sin `--dry-run` ni `--yes`.

Cuando un subcomando como `session list` recibe un error HTTP, informa
`HTTP_STATUS_ERROR` con el estado en `error.details.status`. Una lectura solo
es `retryable` con un 5xx. `session create`, `rename`, `switch` y `delete`
nunca son `retryable` e informan `outcome: "unknown"`. El código de estado no
indica si el cambio se aplicó, así que revisa `session list` antes de volver a
escribir.

## Qué puedes pedirle

Pídelo en términos de tu tarea, no de flags.

**«¿Qué ha capturado el proxy?»**

```bash
sniper-cli capture http list --limit 1
```

El listado no incluye cabeceras ni cuerpos. `capture http get --id <uuid>` los
devuelve para un registro concreto.

**«Marca esa petición de pedido.»**

```bash
sniper-cli capture http annotate --id <uuid> --color red --note "id looks enumerable" --dry-run
```

El dry run indica la llamada exacta a la API, para que Codex te muestre qué va
a hacer. Con `--yes` devuelve el resumen actualizado del registro.

**«Mira solo el objetivo.»**

```bash
sniper-cli --output compact scope set-scope --pattern '*.example.com' --yes
```

**«Abre esa petición en Replay y vuelve a enviarla.»** `replay open` devuelve
un `id` de pestaña para `replay send`. Sobrescribir el destino solo cambia a
dónde se conecta, no la cabecera `Host:` del texto de la petición, y se rechaza
cuando el host capturado es una dirección IP.

Los hallazgos y registros de eventos son de solo lectura: `findings list`,
`findings get --id <uuid>`, `findings count` y `event-log list` no requieren
`--yes`. Las listas devuelven las 100 entradas más recientes por defecto, y
`--session-id` lee otra sesión sin cambiar a ella.

Para todo lo demás, `sniper-cli manifest` lista cada operación,
`sniper-cli schema input <operation>` muestra su JSON Schema y
`sniper-cli examples <operation>` una entrada de ejemplo.
`sniper-cli call <operation> --input '<json>'` ejecuta cualquier operación y
devuelve el resultado dentro de `data`; los subcomandos clásicos devuelven JSON
en bruto. Ver el
[contrato de la CLI](../guides/cli.md#reads-writes-and-the-manifest).

## Qué requiere tu aprobación

Toda escritura necesita `--dry-run` para previsualizarse o `--yes` para
aplicarse. La skill hace que Codex revise primero el dry run. Estas operaciones
requieren especial cuidado:

- La retención del historial HTTP (`capture http retention set`) está
  desactivada por defecto. Conservar las más recientes elimina permanentemente
  las filas más antiguas sin protección por encima de un límite blando, así que
  apruébalo explícitamente. Guardar la política no implica que la limpieza haya
  terminado, y perder una respuesta no implica que no cambiara nada. No
  reintentes automáticamente. Ver el
  [contrato de retención](../../integrations/http-history-retention.md).
- Los cambios del escáner pasivo (`scanner config set-enabled`,
  `scanner builtin set-enabled`, `scanner custom create`, `update`, `delete`)
  no envían tráfico. Las escrituras en conflicto no se reintentan; relee la
  configuración antes de volver a intentarlo. Ver el
  [contrato de la CLI del escáner pasivo](../../integrations/passive-scanner.md).
- El descubrimiento de Recon (`recon start`) rastrea un objetivo autorizado o
  consulta proveedores externos de historial. Previsualiza con `--dry-run`,
  acuerda el objetivo exacto, las fuentes y límites positivos, y luego inicia
  con `--yes`. Cada llamada a Recon necesita un UUID de sesión explícito. El
  historial de proveedores y los nuevos escaneos en urlscan exigen
  confirmaciones de divulgación por separado. Un tiempo de espera agotado en la
  CLI no cancela el trabajo, y Stop no puede cancelar un escaneo remoto ya
  aceptado. Lee primero el
  [contrato de la CLI de Recon](../../integrations/recon.md#cli-and-operator-skill).
- Plantillas de Nuclei: `templates library download` contacta con GitHub, así
  que pide confirmación antes. `templates passive set-enabled` no envía nada.
  `templates scan start` envía las peticiones de las plantillas seleccionadas a
  los objetivos dentro del Scope. Ejecuta `templates scan preview`, pide
  confirmación, inicia con `--yes` y haz seguimiento con `templates scan get`.
  Ver el [contrato de plantillas](../../integrations/nuclei-templates.md).
- La captura del peer de socket observado (`capture http upstream-peer set`)
  está desactivada por defecto. Las observaciones permanecen en los archivos de
  sesión, exportaciones y JSON completos incluso después de desactivarla. Un
  peer puede ser un proxy, un CDN o un endpoint compartido, así que no prueba
  quién opera el origen. Lee primero el
  [contrato de captura, privacidad y recuperación](../../integrations/observed-socket-peer.md).

## Qué ve Codex

Las capturas son tráfico real: `capture http get` devuelve las cabeceras tal
como se enviaron, incluidas `Cookie`, `Authorization` y cualquier token en el
cuerpo. `findings get` devuelve evidencia almacenada que puede contener los
mismos valores; los metadatos de hallazgos y los mensajes del registro de
eventos también pueden ser sensibles. `recon list` incluye URLs, grafías
originales de URLs y ubicaciones de evidencia, lo que puede exponer rutas o
parámetros de consulta incluso sin cuerpos capturados. Nada se redacta. Lo que
lee Codex va al proveedor del modelo y puede acabar en una transcripción o en
un archivo de sesión en disco. La skill le pide resumir respuestas sensibles en
lugar de pegarlas, pero sigue leyéndolas.

Usa una sesión dedicada para trabajar con agentes y mantén fuera de ella las
capturas de tráfico real de usuarios.

## Cuando no funciona

| Síntoma | Causa y solución |
| --- | --- |
| No se captura nada aunque las peticiones funcionan | `curl -x` respeta `no_proxy`, que suele incluir `127.0.0.1`, así que las peticiones a un servidor local omiten el proxy. Revisa `no_proxy` y `http_proxy`. |
| `sniper-cli: command not found` | El binario viene dentro del paquete de la app y Sniper no edita tu perfil de shell salvo que se lo pidas. Ver la [guía de la CLI](../guides/cli.md#getting-it-on-path). |
| Codex no usa la skill | Comprueba que existe `~/.codex/skills/sniper-operator/SKILL.md` y que `CODEX_HOME` no apunte a otra ruta. |

<a id="where-codex-and-claude-code-differ"></a>
## En qué se diferencian Codex y Claude Code

Las dos plantillas de skill solo difieren en el ejemplo de instalación:
`--codex` en lugar de `--claude`. Codex se instala en `~/.codex/skills` (o
`$CODEX_HOME/skills`) y Claude Code en `~/.claude/skills` (o
`$CLAUDE_HOME/skills`); `--codex-dir` y `--claude-dir` las sobrescriben. `--all`
instala ambas, pero no en el mismo directorio. La CLI, su regla de dry run, el
envoltorio JSON y los códigos de salida son idénticos en ambos agentes.

## Límites

- La mayoría de comandos necesitan un `sniper-desktop` o un `sniper` sin
  ventana en ejecución. `skills install`, `manifest`, `schema` y `examples` no.
- Sniper bloquea su directorio de datos, así que una segunda instancia con el
  mismo `SNIPER_DATA_DIR` no arranca. Dale a cualquier instancia controlada por
  agentes su propio directorio de datos.
- Las rutas de esta página son de macOS. Windows incluye los mismos tres
  ejecutables; ver [packaging/windows/README.md](../../../packaging/windows/README.md).
- La API local no autentica clientes de la misma máquina, por lo que la UI
  escucha en loopback por defecto. Un `SNIPER_UI_ADDR` fuera de loopback
  autentica a otros equipos (ver las [notas de arquitectura](../architecture.md)).
  Apunta el agente a una instancia en loopback.
