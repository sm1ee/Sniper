# Sniper en un harness de agentes

[English](../../guides/agent-harness.md) · [한국어](../../ko/guides/agent-harness.md) · [日本語](../../ja/guides/agent-harness.md) · [简体中文](../../zh-cn/guides/agent-harness.md) · **Español**

Esta página está pensada para decidir si Sniper encaja en un harness de agentes.

## Qué es Sniper

Sniper es un proxy de interceptación local. Se sitúa junto al sistema bajo
prueba, registra lo que cruzó la red y entrega a una persona y a un agente los
mismos registros a través de la misma API.

No es un gateway de APIs de LLM: no guarda claves de proveedor ni hace
enrutamiento de modelos, reintentos, medición de tokens ni límites de gasto.
Entre un harness y un proveedor de modelos solo registra esas llamadas. Tampoco
es un proxy inverso ni una plataforma de alojamiento. Es un proxy *directo*
(forward proxy): un cliente envía su tráfico por Sniper, que lo reenvía al host
que el cliente haya pedido.

## Tres entradas, un núcleo

[`web/architecture.svg`](../../../web/architecture.svg), mostrado en el
[README](../../readme/README.es.md), es el mapa:

- Tráfico por proxy: un navegador, aplicación o servicio apunta al listener del
  proxy. Sniper termina HTTPS con su propia CA para que el núcleo vea el texto
  en claro.
- La aplicación de escritorio (`sniper-desktop`), la vista del operador: una
  ventana nativa que aloja la interfaz web y ejecuta el núcleo en el mismo
  proceso. Su [panel Agent](../../integrations/agent-panel.md) (en inglés)
  ejecuta un agente de programación junto a una sesión.
- `sniper-cli`, la vista del agente: una CLI basada en JSON que habla con una
  instancia *en ejecución* mediante su API HTTP en loopback.

La aplicación de escritorio y la CLI usan la misma API local, así que ven los
mismos registros al mismo tiempo. El núcleo mantiene varias sesiones en
paralelo, cada una con sus propios registros, Scope y estado. El listener del
proxy registra en una de ellas, y cualquier otra sesión puede tener su propio
puerto de proxy (`sniper-cli session port open`), de modo que un agente y un
operador pueden capturar cada uno en su sesión a la vez. El núcleo guarda cada
sesión en su propio directorio en disco.
[architecture.md](../architecture.md) explica por qué los límites están trazados
así.

## Ejemplo paso a paso

Ejecuta la instancia del harness aislada. Sniper permite un solo proceso por
directorio de datos. Sin su propio `SNIPER_DATA_DIR`, una instancia o bien se
niega a arrancar (`another Sniper runtime is already using data dir ...`) o, si
no hay nada más en marcha, se engancha a la sesión real del operador.

Los comandos usan una compilación release: ejecuta antes
`cargo build --release --bins` en una copia del repositorio, y escribe
`./target/release/sniper-cli` en lugar de `sniper-cli`. Con una copia instalada,
escribe, en lugar de `./target/release/sniper`, `sniper-server` en macOS y
`sniper` en los demás sistemas.

```bash
SNIPER_DATA_DIR=/tmp/sniper-doc-harness \
SNIPER_UI_ADDR=127.0.0.1:18927 \
SNIPER_PROXY_ADDR=127.0.0.1:18928 \
  ./target/release/sniper &

# comprueba por sondeo en vez de dormir; añade un timeout si corre desatendido
until curl -s -m 1 -o /dev/null http://127.0.0.1:18927/api/settings; do :; done
```

Apunta al proxy la aplicación bajo prueba. Aquí pasan por él cuatro peticiones
hacia un servidor JSON temporal en `127.0.0.1:18937`:

```bash
for p in /api/orders /api/profile /api/missing; do
  curl -s -o /dev/null --noproxy "" -x http://127.0.0.1:18928 \
    -H 'authorization: Bearer REDACTED-TEST-VALUE' http://127.0.0.1:18937$p
done
curl -s -o /dev/null --noproxy "" -x http://127.0.0.1:18928 \
  -H 'content-type: application/json' -d '{"item":"demo"}' \
  http://127.0.0.1:18937/api/orders
```

`--noproxy ""` evita que una entrada `no_proxy` para loopback haga que curl
ignore `-x` y se conecte directamente, con lo que no se capturaría nada.

El agente lee la captura mediante la CLI. El filtrado ocurre en el servidor, así
que el agente solo recibe las filas que pidió. Sin `--limit`, una página incluye
hasta 5000 filas:

```console
$ sniper-cli --api http://127.0.0.1:18927 --output compact capture http list --status-range 4xx --page
{"filtered_total":1,"has_more":false,"hidden_connect_total":null,"items":[{"content_type":"application/json","duration_ms":3,"has_match_replace":false,"has_response":true,"has_user_note":false,"host":"127.0.0.1:18937","id":"81cb7fc3-41b6-47e8-b719-c596e8ae056a","is_websocket":false,"kind":"http","label":"#3 GET 127.0.0.1:18937/api/missing","method":"GET","note_count":0,"path":"/api/missing","request_bytes":0,"response_bytes":22,"scheme":"http","sequence":3,"started_at":"2026-09-17T01:52:05.535326Z","status":404}],"limit":5000,"offset":0,"total":4}
```

Las filas HTTPS tienen el mismo formato con `"scheme":"https"`. Cada túnel deja
además una fila `CONNECT` con `"scheme":"tcp"`, así que tenlas en cuenta al
contar filas.

Toda operación que el manifiesto marque con `side_effect: "write"` devuelve
`CONFIRMATION_REQUIRED` salvo que pases `--dry-run` o `--yes`. `--dry-run`
imprime la operación, la entrada resuelta y una vista previa de la llamada a la
API. Un agente debe mostrar eso a quien revise antes de pasar `--yes`:

```console
$ sniper-cli --api http://127.0.0.1:18927 --output compact scope set-scope --pattern '127.0.0.1:18937' --dry-run
{"api":{"body":{"scope_patterns":["127.0.0.1:18937"],"session_id":null},"method":"POST","path":"/api/runtime"},"command":"scope set-scope","dry_run":true,"input":{"clear":false,"clear_excludes":false,"excludes":[],"file":null,"patterns":["127.0.0.1:18937"],"session_id":null,"stdin":false},"notes":["Use --yes to apply this side-effecting operation after reviewing the dry-run."],"operation":"scope.set","requires_confirmation":true,"side_effect":"write"}
```

`api.body` es lo que envía la llamada. Un dry run no lee ningún archivo ni
stdin, así que solo menciona las líneas que vienen de ahí, sin mostrarlas.
`--pattern` y `--exclude` reemplazan cada uno su lista; un patrón que no nombra
ningún host se rechaza antes de enviar nada. Un patrón no lleva puerto ni ruta:
este cubre todos los puertos de `127.0.0.1`, y la respuesta lo dice en `note`
cuando lo aplicas.

En lugar de `--api`, la CLI acepta `SNIPER_API_ADDR=http://127.0.0.1:18927` o
`SNIPER_DATA_DIR=/tmp/sniper-doc-harness`, con lo que localiza la instancia en
ejecución.

## Qué datos salen y adónde van

`capture http list` solo devuelve metadatos: método, host, ruta, estado,
tamaños, duración y tipo MIME. `capture http get` devuelve el registro completo:
todas las cabeceras de petición y respuesta con sus valores y una vista previa
del cuerpo. Cabeceras `Authorization`, cookies, tokens de sesión y claves de API
se devuelven íntegros, y todo lo que obtenga el agente va allá donde vaya el
contexto del modelo.

Las capturas permanecen en disco dentro del directorio de sesión bajo
`SNIPER_DATA_DIR`, incluso tras reiniciar, hasta que `session delete` o el
borrado del directorio de datos las elimine.

El operador es responsable de:

- fijar el Scope, y bloquear lo que queda fuera cuando no esté permitido
  contactar con ningún otro host
- decidir si un agente tiene acceso solo a `list` o también a `get`
- mantener el directorio de datos fuera de almacenamiento compartido
- revisar los planes de `--dry-run` antes de aplicar `--yes`

Un listener de UI en loopback (el valor por defecto y la opción adecuada para un
harness) no tiene autenticación, así que cualquier proceso que corra en el
equipo puede leer las capturas. Escuchar en una dirección no loopback añade
autenticación solo para clientes de otros equipos, que necesitan el token de un
solo uso que Sniper imprime al arrancar.

## No necesitas Sniper si

- Controlas ambos extremos y puedes registrar logs. El registro estructurado de
  peticiones en tu cliente o servidor es más directo y no requiere una CA.
- Quieres respuestas fijas en vez de observar tráfico real. Un servidor stub o
  una grabación (cassette) da determinismo; Sniper registra la realidad y no la
  reproduce por ti.
- Solo necesitas las llamadas a LLM. Los SDK de proveedores y los gateways ya
  registran peticiones y respuestas con conteo de tokens.
- El tráfico no es HTTP ni WebSocket. Sniper también retransmite otro TCP y UDP
  ([guía](../../guides/tcp-relay.md)), pero solo lo muestra como bytes y texto.
- Nada genera tráfico. La captura pasiva registra lo que envía un cliente.
  [Recon](../../integrations/recon.md) puede rastrear un objetivo autorizado,
  pero como operación separada y consentida. Un agente no debe iniciarla por su
  cuenta para cubrir huecos en el tráfico capturado.

## Límites

- Usa el binario sin ventana `sniper` (`sniper-server` en macOS) dentro de un
  harness.
- `sniper-cli` no arranca ninguna instancia. Sale con `API_UNAVAILABLE` si no
  hay nada escuchando.
- Las instancias de harness en paralelo necesitan un directorio de datos y un
  par de puertos cada una.
- Los patrones de Scope se guardan como host puro, sin esquema, puerto ni ruta:
  `--pattern '127.0.0.1:18937'` se guarda como `127.0.0.1`. La comparación
  también ignora el puerto, mayúsculas/minúsculas y un punto final de raíz DNS.
- La captura HTTPS exige que el cliente confíe en la CA raíz de Sniper. Un
  cliente con fijación de certificados falla en lugar de ser capturado.

Para la superficie de CLI que debe usar un agente, consulta la plantilla de
skill incluida en
[`packaging/skills/claude/sniper-operator/SKILL.md`](../../../packaging/skills/claude/sniper-operator/SKILL.md).
Antes de modificar nada de esto, lee [AGENTS.md](../../../AGENTS.md).
