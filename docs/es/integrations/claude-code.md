# Uso de Sniper desde Claude Code

[English](../../integrations/claude-code.md) · [한국어](../../ko/integrations/claude-code.md) · [日本語](../../ja/integrations/claude-code.md) · [简体中文](../../zh-cn/integrations/claude-code.md) · **Español**

Claude Code controla Sniper a través de [`sniper-cli`](../guides/cli.md), no de
la interfaz gráfica. Una skill incluida le enseña los comandos, que las
escrituras requieren `--dry-run` antes de `--yes`, y que las capturas contienen
credenciales reales.

Para preguntar a Claude Code desde dentro de Sniper, usa el
[panel Agent](../../integrations/agent-panel.md) (en inglés). No necesita
ninguna skill.

## Instalar la skill

```bash
sniper-cli skills install --claude --dry-run
sniper-cli skills install --claude --yes
```

`--dry-run` solo imprime el plan; `--yes` escribe la skill e imprime su ruta.
La skill se instala en `$CLAUDE_HOME/skills`, o en `~/.claude/skills` si
`CLAUDE_HOME` no está definida. `--claude-dir` elige otra carpeta, como
`.claude/skills` dentro de un proyecto.

El archivo instalado es una copia de
[`packaging/skills/claude/sniper-operator/SKILL.md`](../../../packaging/skills/claude/sniper-operator/SKILL.md).
La aplicación de escritorio sobrescribe la copia de la carpeta por defecto en
cada arranque, así que sigue las actualizaciones de Sniper y pierde cambios
locales. Una copia instalada con `--claude-dir` no se actualiza; vuelve a
instalarla tras actualizar Sniper. `skills install` no necesita un Sniper en
ejecución ni toca el `PATH` (ver la
[guía de la CLI](../guides/cli.md#getting-it-on-path)).

### OpenCode

OpenCode lee la misma skill, así que la instalación anterior ya lo cubre. La
[documentación de OpenCode](https://opencode.ai/docs/skills/) indica que busca
`<name>/SKILL.md` en `~/.claude/skills`, `~/.config/opencode/skills` y
`~/.agents/skills`, así como en `.claude/skills`, `.opencode/skills` y
`.agents/skills` de un proyecto. Para dar a OpenCode su propia copia sin tocar
`~/.claude`:

```bash
sniper-cli skills install --claude --claude-dir ~/.config/opencode/skills --yes
```

Instalar en ambas ubicaciones deja dos skills con el mismo nombre, lo que
OpenCode puede señalar como conflicto.

## Comprobar que Claude Code la detectó

```bash
ls ~/.claude/skills/sniper-operator/SKILL.md
claude -p "Answer in one line. Is a skill named sniper-operator available to you?" < /dev/null
```

Reinicia cualquier sesión de Claude Code que estuviera abierta antes de
instalarla.

## Apuntar la CLI a la instancia correcta

Sin `--api`, `sniper-cli` lee `runtime-state.json` desde el directorio de datos:
`$SNIPER_DATA_DIR`, o por defecto `~/.sniper` de la aplicación de escritorio.
Para una instancia de pruebas, pásale el directorio con el que se inició:

```bash
# desde el repositorio fuente, una instancia que usa /tmp/sniper-test
SNIPER_DATA_DIR=/tmp/sniper-test \
SNIPER_UI_ADDR=127.0.0.1:18903 \
SNIPER_PROXY_ADDR=127.0.0.1:18904 \
  cargo run --bin sniper &

# la CLI, apuntando al mismo directorio
SNIPER_DATA_DIR=/tmp/sniper-test sniper-cli --output compact session list
```

Si ninguna instancia usa ese directorio, la CLI sale con código `6` y
`could not discover`. Una copia instalada también tiene el servidor sin ventana:
`sniper-server` en macOS, dentro de la app y en tu `PATH` si la instalaste con
Homebrew, y `sniper` en Windows y Linux.

`--api http://127.0.0.1:PORT`, o `SNIPER_API_ADDR` con el mismo valor, omite la
detección y consulta esa dirección directamente. Indica el puerto a Claude Code
una vez y pasará `--api` en cada llamada.

## Qué puedes pedirle

**«¿Qué ha capturado el proxy?»** `capture http list` devuelve solo metadatos,
así que es la forma barata de revisar una sesión:

```bash
sniper-cli --output compact capture http list --limit 2
```

**«Acota esto a mi objetivo y quita el ruido.»**

```bash
sniper-cli scope set-scope --pattern '*.example.com' --dry-run
sniper-cli --output compact scope set-scope --pattern '*.example.com' --yes
```

Scope filtra las vistas y qué peticiones retiene Intercept; no detiene la captura. Los patrones se
normalizan: `127.0.0.1:18913` se guarda como `127.0.0.1`. Para que además no
salgan peticiones a otros hosts, añade `--block-out-of-scope true`.

**«Retén la próxima petición para verla antes de que salga.»**

```bash
sniper-cli --output compact capture intercept on --yes
sniper-cli --output compact capture intercept list
sniper-cli --output compact capture intercept forward --id <uuid> --yes
```

`intercept_scope_only` es `true` por defecto, así que una petición fuera del
Scope pasa de largo sin error. Configura primero el Scope para tu objetivo.
Después queda retenida la respuesta a la petición que reenvíes. Déjala pasar con
`capture response-intercept list` y
`capture response-intercept forward --id <uuid> --yes`, o apaga la retención:
`capture intercept off --yes` reenvía lo que siga retenido, igual que el
interruptor en la UI.

**«Reenvía ese 404 y dime si se repite.»**

```bash
sniper-cli --output compact replay open --transaction-id <uuid> --yes
sniper-cli --output compact replay send --tab-id <tab-id> --yes
```

`replay open` devuelve una pestaña con `request_text` y unos campos separados
`target_host`/`target_port`. El destino solo define a dónde se conecta, de
forma independiente a la cabecera `Host:` del texto de la petición.
`replay send` devuelve el registro completo de la transacción, etiquetado con
`"notes": ["Sent from Replay."]`.

`findings list`, `findings get --id <uuid>`, `findings count` y `event-log list`
solo leen y no requieren `--yes`. Las listas devuelven las 100 entradas más
recientes por defecto, y `--session-id` lee otra sesión sin cambiar a ella.
`findings retest`, `findings check-inputs` y `findings guess-parameters` envían
peticiones y requieren `--yes`. Ver el
[contrato de la CLI](../guides/cli.md#reads-writes-and-the-manifest).

## Qué requiere tu aprobación

Toda escritura necesita `--dry-run` para previsualizarse o `--yes` para
aplicarse. La skill hace que Claude Code revise primero el dry run. Estas
operaciones requieren especial cuidado:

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

## Qué ve el agente

`capture http list` no devuelve cabeceras ni cuerpos. `capture http get`,
`replay open` y `replay send` devuelven ambos tal cual. Cualquier cookie,
cabecera `Authorization` o token en una captura entra en el contexto del modelo
y en cualquier transcripción o registro que guarde tu instalación de Claude
Code. `findings get` devuelve evidencia almacenada que puede contener los mismos
valores; los metadatos de hallazgos y los mensajes del registro de eventos
también pueden ser sensibles. `recon list` incluye URLs, grafías originales de
URLs y ubicaciones de evidencia, lo que puede exponer rutas o parámetros de
consulta incluso sin cuerpos capturados. Sniper no oculta nada de esto; la skill
solo pide al agente resumir en lugar de pegar. Tú decides qué capturas puede
abrir un agente.

El agente no ve tráfico de otra sesión a menos que pase `--session-id`, ni nada
de la ventana de escritorio. Sí ve el espacio de trabajo de Replay:
`replay list` devuelve todas las pestañas con el texto de su petición y su
historial de envíos. Solo el token OAST configurado vuelve enmascarado como
`********`.

## Cuando no funciona

Todos estos casos devuelven `API_UNAVAILABLE` y salen con código `6`:

- `failed to probe Sniper API at ...`: Sniper no está ejecutándose en la
  dirección indicada en `--api`.
- `could not discover Sniper API address`: no se pasó `--api` y ninguna
  instancia usa el directorio de datos.
- `Sniper API probe returned 404 Not Found`: la dirección de `--api` responde
  HTTP pero no es Sniper.

Si `sniper-cli` no está en `PATH`, el comando sale con `127`; la skill indica al
agente que avise de ello en lugar de recurrir a la interfaz. Si Claude Code
responde a una pregunta sobre Sniper sin ejecutar `sniper-cli`, la skill no se
cargó: repite la instalación y luego la comprobación `claude -p` de arriba.

Cuando `session create`, `rename`, `switch` o `delete` reciben un error HTTP,
devuelven `HTTP_STATUS_ERROR` con `outcome: "unknown"`. El código de estado no
indica si el cambio se aplicó, así que revisa `session list` antes de volver a
escribir.

## Límites

Las rutas de esta página son de macOS. El binario sin ventana `sniper` sirve la
misma API que `sniper-desktop`. La API local no exige autenticación y escucha en
loopback por diseño ([arquitectura](../architecture.md)). Un servidor sin
ventana remoto añade un token inicial, pero apunta siempre el agente a una
instancia en loopback.
