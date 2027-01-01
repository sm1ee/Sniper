# Uso de sniper-cli

[English](../../guides/cli.md) · [한국어](../../ko/guides/cli.md) · [日本語](../../ja/guides/cli.md) · [简体中文](../../zh-cn/guides/cli.md) · **Español**

`sniper-cli` controla una instancia en ejecución de Sniper mediante su API HTTP
local e imprime JSON. Scripts y agentes de programación como Claude Code y Codex
lo usan para trabajar sobre el mismo tráfico capturado que la aplicación de
escritorio.

<a id="getting-it-on-path"></a>
## Añadirlo al PATH

`sniper-cli` viene incluido en la aplicación de macOS y en los paquetes de
Windows, y Homebrew lo añade al `PATH`. Si no, usa **Add to PATH**, que aparece
en el primer arranque y en **Settings ▸ Runtime ▸ Command line**, o en macOS
arranca con `SNIPER_INSTALL_CLI_PATH=1 open -a Sniper`. En macOS, mueve primero
`Sniper.app` a Aplicaciones; el registro añade una entrada a tu perfil de zsh y
a un `~/.bash_profile` o `~/.bashrc` existente. En Windows añade la carpeta de
la aplicación al PATH de usuario; antes de mover una carpeta portable, lee
[propiedad del PATH en Windows](../../../packaging/windows/README.md#cli-and-headless-mode).
Abre una terminal nueva después.

## Comandos habituales

```bash
sniper-cli session list
sniper-cli --output compact capture http list --limit 10
sniper-cli --output compact capture http search --value access_token
sniper-cli --output compact capture http get --id <id> --source src/api/orders.ts
sniper-cli capture browser open --yes
sniper-cli capture http import traffic.har --dry-run
sniper-cli capture http import openapi.yaml --base https://example.com/api --dry-run
sniper-cli capture http export 128 131 --out orders.har
sniper-cli capture http replay --id <id> --dry-run
sniper-cli capture http replay --id <id> --yes
sniper-cli scope set-scope --pattern '*.example.com' --yes
sniper-cli scope set-scope --block-out-of-scope true --yes
sniper-cli fuzzer set-template --request-file request.txt --yes
sniper-cli fuzzer set-payloads --file payloads.txt --yes
sniper-cli fuzzer run --yes
sniper-cli findings list --limit 20
sniper-cli findings get --id <finding-uuid>
sniper-cli findings count
sniper-cli findings report <finding-uuid> <finding-uuid>
sniper-cli findings add --record <id or number> --title 'Any order can be read' --severity high --detail 'No owner check.' --yes
sniper-cli findings retest --id <finding-uuid> --yes
sniper-cli findings edit --id <finding-uuid> --severity low --note 'Only staff can reach this page.' --yes
sniper-cli findings hide --id <finding-uuid> --yes
sniper-cli event-log list --limit 20
sniper-cli --output compact tcp list --contains PING
```

`capture http replay` abre la petición en una pestaña de Replay y no envía nada;
`replay send` la envía. En una plantilla del Fuzzer, `§` va a ambos lados de lo
que sustituyen los payloads.

El relé TCP y UDP está en `sniper-cli tcp`; consulta la
[guía de relé TCP y UDP](../../guides/tcp-relay.md).

## Bloquear peticiones fuera del Scope

`scope set-scope --block-out-of-scope true` es el interruptor **Block
out-of-scope requests** de la pantalla Scope. Está apagado por defecto,
pertenece a una sola sesión y no bloquea nada mientras no haya un Scope.

Encendido, la sesión no conecta con ningún host fuera de su Scope, lo pida quien
lo pida: un navegador en el proxy, Replay, el Fuzzer, un escaneo, Recon o un
relé TCP o UDP. Los hosts de **Out of scope** también cuentan como fuera. Scope
se aplica por host, así que un patrón con ruta cubre el host entero.

- Una petición bloqueada recibe un 403 con el motivo. La primera a cada host
  aparece en HTTP.
- Un túnel bloqueado, que no tiene ninguna petición que listar, queda en el
  Logger.
- Lo que cuenta es el servidor al que va la petición. Un `Host` cambiado en
  Intercept, en Replay o con una regla Replace no la lleva a otro sitio, y solo
  se rechaza si es un host de **Out of scope**.
- Las conexiones ya abiertas al encender el interruptor siguen abiertas.
- Un servidor OAST, los archivos públicos que consulta Recon y las descargas de
  plantillas no son objetivos, y el interruptor no los detiene.

## Un puerto de proxy para cada sesión

El listener del proxy registra tráfico en una sola sesión, la activa. Para
capturar en varias sesiones a la vez —por ejemplo, una por agente o cuenta— dale
a cada sesión su propio puerto.

```bash
sniper-cli session create --name 'agent-a' --no-activate --yes
sniper-cli session port open --id <session-uuid> --yes
curl -x http://127.0.0.1:18081 https://example.com/
sniper-cli capture browser open --session-id <session-uuid> --agent --yes
sniper-cli --output compact capture http list --session-id <session-uuid> --limit 10
sniper-cli session port list
sniper-cli session port close --id <session-uuid> --yes
```

- `--no-activate` crea la sesión sin cambiar dónde registra el listener del
  proxy.
- `session port open` imprime `proxy_addr`. Todo lo que pase por esa dirección
  se registra en la sesión, sea cual sea la sesión activa.
- Cada sesión conserva su número de puerto hasta que se elimina, y ninguna otra
  sesión lo recibe. Los números empiezan en 18081. El puerto solo escucha en
  `127.0.0.1`.
- Al reiniciar Sniper ningún puerto queda abierto. Ábrelo de nuevo y mantendrá
  el mismo número. Como máximo puede haber 16 abiertos a la vez.
- La sesión activa usa el listener principal del proxy y no obtiene puerto
  propio. No se puede cambiar a una sesión con un puerto abierto ni eliminarla:
  cierra antes su puerto. Mientras tanto, `session switch` y `session delete`
  responden 409 con ese motivo.
- `capture browser open --session-id` abre un navegador para esa sesión:
  conectado a su puerto —que abre si estaba cerrado— y con un perfil que no
  comparte ninguna otra sesión. Aside no se abre así, porque su comando no puede
  apuntar a una ventana concreta.
- `session port list` indica para cada sesión si un navegador abierto por Sniper
  sigue enviándole tráfico y continúa en ejecución (`browser`). Se refiere a un
  navegador preconfigurado en el puerto por el que recibe la sesión: el del
  listener principal para la sesión activa, o el puerto propio de la sesión. La
  lista de sesiones de la UI lo muestra con un globo delante del puerto. Un
  navegador apuntado al proxy manualmente no se detecta.
- `session port list` también lista los listeners del relé TCP y UDP activos en
  cada sesión (`tcp`): puerto local, destino y si están corriendo. Una sesión
  ejecuta sus listeners mientras es la activa o tiene abierto su puerto. `tcp
  listeners add --session-id <session-uuid>` abre el puerto de la sesión si
  estaba cerrado, y cerrar el puerto detiene los listeners de esa sesión.
- Indica la sesión en cada comando con `--session-id <session-uuid>`.
- Se puede escribir en una sesión mientras hay trabajo en curso en ella. Un
  Replay en vuelo ya no hace que una nota, un guardado del espacio de trabajo o
  un segundo Replay en la misma sesión respondan 409, esté activa o no la
  sesión.
- `session switch` mueve el listener del proxy y nada más. Espera —o corta con
  `--force`— el trabajo de la sesión que deja. El trabajo iniciado por la API en
  la sesión a la que cambia sigue su curso.
- La UI muestra una sesión sin cambiar a ella. Su opción «Record :8080 here»
  equivale a `session switch`, y «Open a port» a `session port open`.
- Cada sesión guarda quién la creó. La CLI indica el agente que la ejecuta
  (Claude Code, Codex o `SNIPER_ACTOR`), y la lista de sesiones de la UI lo
  muestra delante del nombre: un icono para Claude y Codex, o el nombre para
  cualquier otro. Una sesión creada sin agente no muestra nada.
- La lista de sesiones agrupa sesiones en grupos: desde el menú de la sesión
  («Move to …», «New group…»), desde «New group» encima de la lista o
  arrastrando una sesión a un grupo. El `+` de un grupo crea una sesión dentro
  de él. Una sesión sin grupo aparece bajo «Default», el nombre que la lista da
  a no tener grupo; la CLI trata ese nombre igual. Para la CLI, un grupo son las
  sesiones que llevan su nombre, así que al salir la última el grupo desaparece.
  La lista conserva además un grupo creado o arrastrado allí aunque no tenga
  ninguna sesión.
- El orden de sesiones y grupos, las sesiones fijadas, el criterio de
  ordenación, lo que muestra cada fila bajo el nombre y el ancho de la lista son
  solo de la UI y la CLI no los lee.

```bash
sniper-cli session create --name 'agent-a' --no-activate --group 'example.com' --yes
sniper-cli session group set --id <session-uuid> --name 'example.com' --yes
sniper-cli session group clear --id <session-uuid> --yes
sniper-cli session group rename --from 'example.com' --to 'example.com prod' --yes
sniper-cli --output compact session group list
```

- `session group list` imprime `group` y `created_by` de cada sesión.
  `session list` mantiene los campos que ya tenía.
- `session group rename` mueve todas las sesiones del grupo en una sola
  escritura. Si ya existe un grupo con el nuevo nombre, las absorbe.

<a id="replace-rules-and-scripts"></a>
## Reglas Replace y scripts

```bash
sniper-cli --output compact capture auto-replace list --summary
sniper-cli capture auto-replace test --script sign.js --id 128
sniper-cli capture auto-replace add-script sign.js --host api.example.com --used-in proxy,replay --yes
sniper-cli capture auto-replace test --rule sign --id 128 --place replay
sniper-cli capture auto-replace set --file rules.json --dry-run
```

`list` imprime las reglas completas, tal como las recibe `set`: `set` reemplaza
la lista entera. `list --summary` da una fila corta por regla, con su nombre,
dónde se usa, si está activada y la primera línea de un script.

`add-script` añade un archivo JavaScript como regla, al final de la lista, y no
toca las demás reglas. Su nombre es `--name` o el del archivo. Si ya hay un
script con ese nombre, recibe el código nuevo: lo que no indiques queda como
estaba, y el script queda activado salvo que pongas `--off`. Uno nuevo se usa en
el proxy, Replay y el Fuzzer, y no en las comprobaciones salvo que `--used-in`
lo indique. Con `-`, el código llega por stdin.

`test` ejecuta una regla sobre una petición capturada y su respuesta, y muestra
ambas antes y después. No envía ni guarda nada. La regla es una guardada
(`--rule`), un script (`--script`) o una regla en JSON (`--file`).

Un error nombra la línea del script. En una captura, las `notes` de la fila
indican qué regla la cambió, qué script falló y por qué, y cuál no se ejecutó
sobre una respuesta que se pasó tal como llegaba. Lo que puede hacer un script
está en [Depuración de HTTP con Sniper](http-debugging.md#a-rule-as-a-script).

<a id="reads-writes-and-the-manifest"></a>
## Lecturas, escrituras y el manifiesto

Las operaciones marcadas con `side_effect: "write"` en `sniper-cli manifest`
requieren `--dry-run` para previsualizar o `--yes` para aplicar. Los subcomandos
imprimen el JSON en bruto de la API. `call` ejecuta cualquier operación del
manifiesto por nombre y envuelve su resultado en un sobre JSON; el resultado
está en `data`. `--output compact` imprime JSON en una sola línea.

```bash
sniper-cli manifest
sniper-cli schema input replay.send
sniper-cli examples capture.http.list
sniper-cli --output compact call capture.http.list --input '{"limit":20,"page":true}'
sniper-cli --output compact call replay.send --input '{"tab_id":"<tab-id>"}' --dry-run
sniper-cli --output compact call replay.send --input '{"tab_id":"<tab-id>"}' --yes
printf "%s" "$OAST_TOKEN" | sniper-cli capture oast configure --provider custom --url https://oast.example --token-stdin --yes
```

`replay list` imprime todo el espacio de trabajo, cada pestaña con su petición y
sus respuestas. `replay list --summary` imprime en su lugar una fila corta por
pestaña: su ID, etiqueta, grupo, quién la abrió, método, URL, último estado y
número de envíos.

La ventana y otros comandos también guardan el espacio de trabajo, con sus
pestañas de Replay. `replay send` y `fuzzer run` lo intentan de nuevo cuando
otro lo guardó antes, y solo fallan con `WORKSPACE_CONFLICT` si cambió su propia
pestaña o su borrador; en ese caso no se envió nada. Si la petición o el ataque
salió y no se pudo guardar el espacio de trabajo, el código es `PARTIAL_APPLY` y
la respuesta está en `error.details.record` (`error.details.attack` con
`--async`). No lo envíes otra vez por ese motivo.

## Hallazgos y registro de eventos

Los comandos `findings` y `event-log`, salvo `findings add`, `retest`,
`check-inputs`, `guess-parameters`, `edit`, `hide` y `unhide`, solo leen y no
necesitan `--yes`. Leen la sesión activa, u otra con `--session-id <uuid>` sin cambiar a
ella; `call` devuelve el ID usado en `meta.session_id`. Las listas devuelven las
100 entradas más recientes por defecto, `--limit` debe ser positivo y no hay
paginación. `findings get` devuelve la evidencia tal como se capturó, sin
ocultar nada, así que revísala antes de pasarla a un agente o guardarla.

`findings report` imprime hallazgos en Markdown, igual que los copia **Copy
report** en [Findings](http-debugging.md#findings-in-the-history). Los valores
cuyo nombre dice que inician sesión se sustituyen por `[hidden]`, y se omite el
cuerpo de un archivo, un secreto o un error.

`findings add` anota un hallazgo tuyo para una petición capturada, igual que
**Add finding…** en el menú de una petición. `--control` nombra una petición
capturada en la que el fallo no debe aparecer, y cada `--shows`, una parte de la
respuesta que distingue las dos:

```bash
sniper-cli findings add --record 14 --title 'Any order can be read' --severity high \
  --detail 'Another account gets the order.' --control 12 \
  --shows '{"status":200}' --shows '{"text":"\"owner\":\"bob\""}' --yes
```

`text` es un texto del cuerpo, y `{"header":{"name":"Location","value":"…"}}`,
uno de una cabecera. No envía nada. Para una petición que una secuencia envió
después de otra, omite `--control`: el hallazgo tiene los pasos anteriores, y
`findings retest` ejecuta de nuevo esa secuencia. Findings lo lista bajo
**You**, o bajo **Agent** si un agente controla `sniper-cli`.

`findings retest` envía de nuevo las peticiones de un hallazgo e imprime el
resultado: `result` es `still_there`, `not_reproduced`, `gone`, `control_same` o
`signed_out`, y `says` lo expresa con palabras. `sent` cuenta todas las
peticiones que salieron, y `--dry-run` indica cuántas pueden salir. Funciona con
un hallazgo que tiene un
[control](../../integrations/agent-panel.md#checking-a-finding) (en inglés), y
con uno que tiene
[pasos](http-debugging.md#a-finding-that-needs-several-requests), que nunca da
`gone`. Si su petición, o un paso anterior, puede cambiar algo, como un POST,
necesita `--once`, y cada petición se envía una sola vez.

Las comprobaciones del menú de una petición también tienen comandos. Los enlaces
explican qué envía cada una y qué significan sus resultados. Si una respuesta
tiene `says`, ese es el resultado en palabras, y `finding`, un hallazgo que
escribió la comprobación:

- [`findings check-inputs`](http-debugging.md#checking-the-values-of-a-request)
  necesita `--can-change` para una petición que puede cambiar datos, como un
  POST. Cada elemento de `values` tiene `came`: `reacts`, `nothing` o `unclear`.
  `tries` y `addresses` indican qué más sale, qué riesgo tiene una contraseña
  que lleve la petición y qué no se prueba.
- [`findings guess-parameters`](http-debugging.md#guessing-parameters): `values`
  contiene los nombres que hicieron algo, y `came` es `changes`, `comes_back` o
  `unclear`. `from_the_cache` es la fila en la que una caché dio a otros el
  valor de una cabecera.
- [`access check`](http-debugging.md#checking-who-else-gets-the-same) y
  [`access around`](http-debugging.md#trying-ways-around-a-403): `--dry-run`
  cuenta lo que envían.
- [`access other-site`](http-debugging.md#trying-a-request-as-another-site) y
  [`access token`](http-debugging.md#checking-the-token-of-a-request): `came` es
  `found`, `not_found` o `unclear`, y `shown_by`, la petición que lo demuestra.
  Para una escritura, `asks` es cuántas veces sale OPTIONS, y con `--ask-only` la
  escritura no se envía.
- [`access change --as-another-site`](http-debugging.md#as-another-site) no
  tiene `says` y no escribe ningún hallazgo. `goes`, con `--dry-run`, indica
  cómo sale la escritura y qué no se envía, y `went`, cómo salió. `verdict` es
  `sent`, y `why` y `changes` indican qué ocurrió.

`findings edit` cambia la severidad de un hallazgo (`--severity`) y su nota
(`--note`), y el título (`--title`) de uno que añadió alguien. Lo que no indicas
se conserva, y una nota vacía quita la nota. `findings get` muestra en
`original` lo que había antes.

`findings hide` saca un hallazgo de la lista y del recuento, y ningún nuevo
análisis lo recupera. `findings list --hidden` lista los ocultos, y
`findings unhide` devuelve uno a la lista.

## Skills de agente

```bash
sniper-cli skills install --all --dry-run
sniper-cli skills install --all --yes
```

Esto instala la skill `sniper-operator` para Claude Code y Codex.
`sniper-cli skills status --all` comprueba si las copias instaladas coinciden
con esta compilación. Cada arranque de la aplicación de escritorio sobrescribe
las copias en las carpetas por defecto (`~/.claude/skills` y `~/.codex/skills`,
o `$CLAUDE_HOME/skills` y `$CODEX_HOME/skills` si están definidas), así que los
cambios manuales allí no persisten. Una copia instalada con `--claude-dir` o
`--codex-dir` no se toca. OpenCode lee la skill de Claude Code (ver la
[guía de Claude Code](../integrations/claude-code.md#opencode)).

## Contratos

- [Descubrimiento de endpoints en Recon](../../integrations/recon.md): leer, iniciar y detener trabajos de descubrimiento, con consentimiento explícito por objetivo y servicio (en inglés).
- [Plantillas de Nuclei](../../integrations/nuclei-templates.md): biblioteca de plantillas, plantillas pasivas, escaneos manuales y automáticos (en inglés).
- [Service Map](../../integrations/service-map.md): mapa pasivo de orígenes capturados y qué devuelve `scope service-map` (en inglés).
- [Configuración del escáner pasivo](../../integrations/passive-scanner.md): activar o desactivar comprobaciones integradas y gestionar reglas propias (en inglés).
- [Edición de configuración guardada](../../integrations/saved-configuration-edits.md): cambiar una regla de interceptación guardada o la etiqueta de una pestaña de Replay (en inglés).
- [Pestañas de Replay guardadas](../../integrations/saved-replay-tabs.md): cerrar, duplicar y fijar pestañas HTTP de Replay guardadas (en inglés).
- [Saved data v1](../../integrations/saved-data-v1.md): operaciones opcionales `saved.v1.*` con recibos duraderos de mutación (en inglés).
- [Retención del historial HTTP](../../integrations/http-history-retention.md): limpieza automática, desactivada por defecto; cuando está activa, elimina permanentemente las filas más antiguas sin protección (en inglés).
- [Captura del peer de socket observado](../../integrations/observed-socket-peer.md): desactivada por defecto; cuando está activa, registra el peer de socket de futuras respuestas, que puede ser un proxy o CDN (en inglés).
