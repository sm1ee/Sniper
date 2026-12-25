# Depuración de HTTP con Sniper

[English](../../guides/http-debugging.md) · [한국어](../../ko/guides/http-debugging.md) · [日本語](../../ja/guides/http-debugging.md) · [简体中文](../../zh-cn/guides/http-debugging.md) · **Español**

Sniper es un proxy de interceptación. Esta guía explica cómo ver qué envió un
cliente a través de él, qué volvió y qué ocurre cuando modificas una petición.
La interfaz de escritorio y `sniper-cli` controlan el mismo proceso en
ejecución.

Para la instalación consulta [README.es.md](../../readme/README.es.md); para el
diseño, [architecture.md](../architecture.md).

## Cómo iniciarlo

`sniper-desktop` es la aplicación, una ventana que ejecuta el proxy en el mismo
proceso. `sniper` es el mismo servidor sin ventana. Ambos aceptan tráfico del
proxy en `127.0.0.1:8080`. `sniper` sirve la interfaz y la API local en
`127.0.0.1:23001`. `sniper-desktop` toma un puerto libre en cada arranque salvo
que `SNIPER_UI_ADDR` fije uno, y lo muestra como **UI listener** en
**Settings ▸ Runtime**.

Sniper bloquea su directorio de datos, así que una segunda instancia sobre el
mismo directorio sale con
`another Sniper runtime is already using data dir ...`. Prueba los pasos
siguientes en una instancia temporal con su propio directorio y puertos, no en
tu sesión habitual. Su interfaz está en `http://127.0.0.1:18901`.

```bash
SNIPER_DATA_DIR=/tmp/sniper-doc-http \
SNIPER_UI_ADDR=127.0.0.1:18901 \
SNIPER_PROXY_ADDR=127.0.0.1:18902 \
  ./target/release/sniper &

until curl -s -o /dev/null -m 1 http://127.0.0.1:18901/api/runtime; do sleep 0.2; done
```

Envía el tráfico de prueba a un servidor temporal, no a un sitio de terceros:

```bash
cat > /tmp/sniper-doc-http-upstream.py <<'PY'
from http.server import BaseHTTPRequestHandler, HTTPServer
import json

class Upstream(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def respond(self):
        self.rfile.read(int(self.headers.get("content-length") or 0))
        body = json.dumps({"method": self.command, "path": self.path}).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    do_GET = do_POST = respond

    def log_message(self, *args):
        pass

HTTPServer(("127.0.0.1", 18911), Upstream).serve_forever()
PY
python3 /tmp/sniper-doc-http-upstream.py &
```

## Abrir la interfaz desde otra máquina

Una dirección de UI distinta de loopback, como `192.168.1.10`, o `0.0.0.0` para
todas las interfaces, activa la autenticación:

```bash
SNIPER_DATA_DIR=/tmp/sniper-headless \
SNIPER_UI_ADDR=192.168.1.10:23001 \
  cargo run --bin sniper
```

Los clientes desde otros equipos abren la URL con el token inicial de un solo
uso que Sniper imprime al arrancar. La interfaz va por HTTP en claro, así que en
redes no confiables usa un túnel SSH o un proxy inverso TLS con autenticación.

## Apuntar un cliente al proxy

Configura el proxy HTTP del navegador en `127.0.0.1:8080` desde los ajustes de
red del sistema en macOS y Windows, o con una extensión de proxy. Con curl usa
`-x`:

```bash
unset http_proxy HTTP_PROXY https_proxy HTTPS_PROXY all_proxy ALL_PROXY no_proxy NO_PROXY

curl -s -x http://127.0.0.1:18902 'http://127.0.0.1:18911/api/orders?status=open'
curl -s -x http://127.0.0.1:18902 -X POST http://127.0.0.1:18911/api/orders \
  -H 'content-type: application/json' -d '{"sku":"A-1"}'
```

El `unset` importa: si `no_proxy` incluye loopback, curl ignora `-x` y Sniper no
captura nada.

Cuando el proxy escucha fuera de loopback, a un cliente de otra máquina se le
rechaza cualquier puerto donde escuche el propio Sniper: la interfaz, el proxy y
el puerto DevTools de un navegador preconfigurado, en cualquier dirección de
esta máquina. También se rechaza un nombre de host en uno de esos puertos, así
que `http://example.com:8080` falla desde ese cliente mientras el proxy de
Sniper esté en el 8080. Cambia el proxy a otro puerto para alcanzar un sitio
así.

<a id="or-open-a-browser-that-is-already-wired"></a>
### O abre un navegador ya preconfigurado

Sniper también puede abrir un navegador con el proxy y el certificado ya
configurados: pulsa **Open browser** en la barra superior o en un historial
vacío. Su flecha lista los navegadores instalados, marca el predeterminado e
incluye **Make default**; **More browsers…** muestra los demás, con un enlace
para instalarlos. Dos casillas aplican solo a esa apertura: **Let an agent drive
it** (`--agent`) y **Throwaway profile** (`--fresh`), que se borra al cerrar el
navegador.

Desde la CLI:

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture browser list
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture browser open --browser chrome --agent --yes
```

`capture browser list` muestra todos los navegadores que Sniper conoce en esta
plataforma, estén instalados o no. `"default": true` marca el que se abre si no
indicas ninguno, y `"preferred": true` la elección guardada; ambos se omiten
cuando son `false`. Un navegador no instalado lleva `"installed": false` y un
`install_url` a la página de descarga del fabricante (el enlace **Install** del
menú). Si falta un requisito, como el comando o la skill de agente de ego,
incluye un `hint` indicando dónde mirar. Sniper nunca instala un navegador ni
una skill.

`capture browser prefer --browser <name|auto> --yes` guarda la preferencia por
usuario, y `auto` (**Use auto** en el menú) la borra. `--browser` acepta
`chrome`, `edge`, `brave`, `chromium`, `ego`, `aside` o `browseros-neo`. Sin
preferencia guardada, Sniper abre el primero instalado en este orden: ego,
Aside, BrowserOS neo, Chrome, Edge, Brave y Chromium. Si el navegador guardado
se desinstaló, recurre a ese orden y lo indica en `warnings`.

Un navegador abierto para una sesión que no es la activa tiene un perfil
propio, así que empieza sin sesión iniciada. **Share sign-ins** en el menú de
**Open browser** (`capture browser share-sign-ins --enabled true --yes`) hace
que un navegador empiece con las cookies de todos los navegadores de Sniper del
mismo tipo: basta con iniciar sesión una vez, en cualquiera de ellos, para que
el siguiente que se abra la tenga. Si varios tienen la misma cookie, se usa la
que se actualizó más tarde. En Windows, y en Linux sin el comando `sqlite3`,
solo se usan las del navegador que guardó sus cookies por última vez.
A diferencia de las dos casillas, este interruptor se guarda.
La copia se hace al arrancar el navegador, desde las cookies en disco, que
Chromium escribe cada 30 segundos aproximadamente; un inicio de sesión
posterior queda en su propia ventana, y el almacenamiento local no se copia.
Viene desactivado: probar como dos usuarios exige navegadores separados. El
resultado de `capture browser open` indica el color de la ventana (`color`,
`color_name`), y `session port list` el de cada sesión (`browser_color`,
`browser_color_name`). ego lite 0.6.5 y posteriores no muestran el color en la
ventana; un agente que maneja ego pone el nombre de la sesión en el nombre de su
espacio de tareas.

| Navegador | Plataformas | Cómo lo controla un agente |
|---|---|---|
| Chrome, Edge, Brave, Chromium | macOS, Windows, Linux | el protocolo DevTools (Playwright, chrome-devtools-mcp) |
| [ego](https://lite.ego.app/) | macOS | la CLI propia de ego y su skill de agente |
| [Aside](https://aside.com/) | macOS, Windows | el REPL de la CLI de Aside |
| [BrowserOS neo](https://docs.browseros.com/neo/install) | macOS, Windows | su servidor MCP |

`capture browser open` inicia un proceso, por lo que requiere `--yes`, o
`--dry-run` para ver antes la petición. La salida indica cómo conectarse al
navegador:

```json
{"browser":"chrome","driver":"cdp","control":{"driver":"cdp","endpoint":"http://127.0.0.1:53469"},
 "fresh":false,"pid":39189,"profile_dir":"…/browser-profiles/chrome",
 "proxy":"127.0.0.1:18902","url":"about:blank"}
```

El navegador recibe:

- El proxy y la CA raíz de Sniper solo para ese proceso del navegador, sin
  añadir nada al sistema operativo ni a ningún almacén de certificados.
- Loopback a través del proxy, para que una aplicación local aparezca en el
  historial. Chromium envía `localhost` y `127.0.0.1` en directo por defecto.
- Su propio perfil, separado de tu perfil habitual. `--fresh` usa un perfil
  temporal que se borra al cerrar el navegador. En macOS, cerrar la última
  ventana no sale de la aplicación.
- Un puerto DevTools solo con `--agent`. Ese puerto permite a cualquier proceso
  local controlar un navegador que guarda tus sesiones iniciadas. En BrowserOS
  neo, `--agent` activa en su lugar su propio servidor. ego y Aside no tienen
  puerto y su `control` se devuelve siempre.

#### Conservar sesiones entre arranques

Cada navegador guarda un perfil en `<SNIPER_DATA_DIR>/browser-profiles/<browser>`.
Inicia sesión una vez en la ventana que abrió Sniper. Los arranques posteriores
reutilizan esa sesión si mantienes el mismo directorio de datos y no usas
`--fresh`. Sniper no copia credenciales de otro perfil. Si un sitio vuelve a
pedirte iniciar sesión, compara la ruta del perfil en `chrome://version` entre
arranques.

Para una prueba limpia puntual usa `--fresh`; el perfil guardado queda intacto.
Para borrar sesiones guardadas, limpia los datos del sitio dentro del navegador
que abrió Sniper; Sniper no tiene un botón propio para reiniciarlo. No borres
los datos del sitio ni el almacén de contraseñas de Aside para depurar un aviso
repetido de inicio de sesión.

Aside y ego tienen sus propias cuentas y pantallas de primer inicio:

- Sniper no omite la pantalla de cuenta de Aside. Aside admite perfiles locales
  sin cuenta ([changelog](https://docs.aside.com/changelog/native), v1.0.728.1),
  pero [sus propios modelos de IA](https://docs.aside.com/help/ai) sí la
  requieren. Si la pantalla inicial vuelve a aparecer tras reiniciar, comprueba
  la versión: se corrigió en v1.0.922.1. La CLI `aside` inicia sesión aparte
  (`aside account status`) y Sniper no toca sus credenciales.
- Completa la configuración inicial de ego antes de usar el flujo con agentes.
  Es lo que registra el comando `ego-browser`
  ([guía rápida](https://lite.ego.app/document/en/docs/quick-start)). Sniper no
  crea Spaces en ego. Un agente que cree uno con la
  [API nativa de ego](https://github.com/citrolabs/ego-lite/blob/main/docs/native-bindings-api.md)
  debe referirse a él por su ID numérico, ya que los nombres pueden repetirse.
  Un Space completado pertenece al usuario; no lo reclames automáticamente.

#### Dos formas de controlarlo

El navegador decide `driver`, y el campo `control` de la respuesta indica cómo
llegar a él:

| | `chrome`, `edge`, `brave`, `chromium` | `ego` | `aside` | `browseros-neo` |
|---|---|---|---|---|
| `driver` | `cdp` | `ego-cli` | `aside-cli` | `browseros-mcp` |
| `control` | `{"driver":"cdp","endpoint":"http://127.0.0.1:<port>"}` | `{"driver":"ego-cli","server_name":"…","command":"ego-browser --ego-server-name=… nodejs -e '<script>'"}` | `{"driver":"aside-cli","command":"aside repl '<code>'"}` | `{"driver":"browseros-mcp","endpoint":"http://127.0.0.1:<port>/mcp"}`, con `--agent` |
| Acciones del agente | un cliente CDP que aportes tú | integradas | integradas, mediante su REPL | integradas, mediante MCP |
| Snapshot con `@ref`, traspaso al usuario, cursor visible | no | sí | no documentado | no documentado |
| Plataformas | macOS, Windows, Linux | macOS | macOS, Windows | macOS, Windows |
| Requisitos en la máquina | ninguno | ego lite, su comando y su skill de agente | Aside y su comando `aside` | BrowserOS neo |

Un agente que abra un navegador sin especificar cuál debe leer `driver` y
`control` de la respuesta en lugar de asumir un endpoint DevTools.

Con `cdp`, conecta cualquier cliente CDP a `control.endpoint`, como
`connectOverCDP` de Playwright o chrome-devtools-mcp con `--browserUrl`. Sniper
no incluye ninguno.

Con `ego-cli`, usa la skill de agente propia de ego y pasa el nombre de servidor
de `control` en cada comando `ego-browser`:

```bash
ego-browser --ego-server-name=sniper-18902-3f2a9c1d nodejs -e '
const task = await taskSpace("check the menu");
const page = task.page("p1");
await page.goto("https://example.com/", { timeout: 40000 });
console.log(String(await page.snapshot()));
' 2>&1
```

- Sin el nombre de servidor controlarás tu ego habitual, con tu perfil personal
  y sin proxy, así que no se capturará nada. La skill de ego no menciona esta
  opción.
- `console.log` dentro de `ego-browser nodejs` escribe a stderr y deja stdout
  vacío. Léelo con `2>&1`; una comprobación con `2>/dev/null` nunca se cumple.
- Haz clic como una persona: toma un snapshot, elige un elemento por su `@ref` o
  un localizador `loc=`, haz `page.click` sobre él y luego usa `waitForURL` o
  toma otro snapshot. `page.goto` salta lo que hace el script del sitio al hacer
  clic y envía una petición distinta.

Con `aside-cli`, controla Aside mediante `aside repl '<code>'` con pasos
deterministas, no a través de su asistente (`aside "<task>"`, `aside exec`). El
comando `aside` controla la instancia de Aside que esté abierta, así que cierra
antes cualquier otro Aside o no se capturará nada. Sniper envía en directo el
daemon compartido de Aside (`127.0.0.1:21420`) para mantener su tráfico de
cuenta y gestor de contraseñas fuera del historial. En el primer arranque de un
perfil Aside no muestra la página solicitada; abrirlo de nuevo sí la muestra.

Con `browseros-mcp`, abre con `--agent` y conecta un cliente MCP (Streamable
HTTP) a `control.endpoint`. Sin `--agent` el servidor queda apagado. Con él, el
navegador también escucha en todas las interfaces de red (puertos 9010 y 9011
por defecto). El navegador siempre abre un puerto DevTools en loopback (9110 por
defecto), que Sniper no puede desactivar. Las llamadas de sus páginas al
servidor quedan fuera del historial. Un perfil `--fresh` puede devolver un aviso
en lugar de `control`: su servidor incluido no puede abrir la base de datos
compartida `~/.browserclaw` si un servidor más reciente la actualizó. Usa el
perfil persistente, que mantiene el servidor nuevo.

#### Volver a abrir, límites y avisos

- Volver a abrir mientras un navegador corre en el mismo perfil abre otra
  ventana en él (`"reused": true`).
- Si el navegador en ejecución se abrió para otro proxy, o sin el puerto
  DevTools que ahora pides, la apertura se rechaza indicando el motivo. Cierra
  el navegador por completo y ábrelo de nuevo (con `--agent` si necesitas el
  puerto), o abre uno separado con `--agent --fresh`.
- Navegadores distintos pueden ejecutarse en paralelo. Pueden abrirse hasta ocho
  navegadores `--fresh` a la vez.
- El puerto DevTools se rechaza mientras el proxy escuche fuera de loopback, ya
  que ese proxy reenviaría peticiones a puertos locales. La comprobación solo se
  hace al abrir el navegador, así que cierra cualquier navegador con puerto
  DevTools antes de cambiar el proxy a una dirección no loopback.
- Si un navegador falla al arrancar o termina de inmediato, aparece en
  `warnings` (un aviso en la UI) con el final de su salida. Un perfil
  persistente guarda la salida completa en `sniper-launch.log`.
- Un navegador nuevo también contacta con su fabricante (actualizaciones,
  variaciones, informes de fallos), sobre todo en el primer arranque de un
  perfil nuevo. Filtra el historial por tu host objetivo para ocultar ese
  tráfico.

## Enviar tráfico por otro proxy

En **Capture → Settings**, activa **Proxy chain** e introduce el proxy upstream,
como `http://127.0.0.1:8081` o `socks5h://127.0.0.1:1080`, con usuario y
contraseña opcionales. El tráfico capturado, Replay, Fuzzer y Sequence pasarán
por él. Si falla, las peticiones fallan; Sniper no vuelve a conexión directa.
Los hosts en **Connect directly to** (patrones de Scope como `*.example.com`) lo
omiten.

El ajuste es por sesión y la contraseña se guarda en los archivos de sesión en
disco. `sniper-cli capture proxy` lee la configuración y
`sniper-cli capture proxy --stdin --yes` la reemplaza desde JSON con `enabled`,
`url`, `username`, `password` y un array opcional `bypass_hosts`.

## Ver llegar las peticiones

En la interfaz, la subpestaña **HTTP** de **Capture** muestra el tráfico
registrado que cumple los filtros actuales. El interruptor **Capture** está
encendido mientras se graba. La palabra a su lado indica los demás estados:

- **Paused**: la captura HTTP está desactivada; el tráfico sigue pasando.
- **Capture unconfirmed**: Sniper no pudo confirmar el resultado de un cambio
  explícito de captura, así que puede estar encendida o apagada. El tooltip
  muestra el último estado confirmado y qué pedirá el siguiente clic. Sniper no
  reintenta el cambio automáticamente.

Desde la CLI:

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http list --limit 10
```

El resultado es un array JSON. En resumen, las dos peticiones anteriores son:

```
#2 POST   http://127.0.0.1:18911/api/orders -> 200 (3 ms)
#1 GET    http://127.0.0.1:18911/api/orders?status=open -> 200 (8 ms)
```

`capture http list` también admite `--host`, `--method`, `--status`,
`--status-range`, `--mime`, `--since` y `--query`, además de `--page` para
metadatos de paginación. `--query` solo busca en metadatos de petición: método,
host, ruta, estado y tipo MIME. Para buscar un valor en cabeceras o cuerpos, usa
`search`:

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http search --value A-1 --side request-body
```

Las coincidencias se agrupan por transacción, cada una con `side`, `offset` y
`context`. Un resultado vacío solo significa que el valor no existe cuando
`complete` es `true`. En caso contrario, `stopped_by` indica si se agotó
`--max-matches` o `--byte-budget`; la búsqueda empieza por las transacciones más
recientes. `unsearchable` cuenta las transacciones cuyo cuerpo no se pudo leer, y
`partly_searched` las que tienen un cuerpo cortado en el límite de captura o aún
comprimido.

## Leer una transacción

Haz clic en una fila de la UI para abrir el panel de detalle. Desde la CLI:

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http get --id <transaction-id>
```

La respuesta contiene `method`, `scheme`, `host`, `path`, `status`,
`duration_ms` y los objetos `request` y `response`. Cada uno incluye `headers`,
`body_preview`, `body_size`, `body_encoding`, `content_type` y
`preview_truncated`.

Un cuerpo gzip con varios miembros se decodifica completo. Si un miembro está
dañado o el resultado supera el límite de decodificación de 16 MiB, Sniper
conserva los bytes codificados en lugar de un resultado parcial. `body_size`
mantiene el tamaño en red; un cuerpo decodificado añade `decoded_body_size` y
`content_decoded`. Las capturas anteriores a este cambio conservan sus vistas
previas; vuelve a capturar el tráfico para ver el resto.

## Renderizar una respuesta

La pestaña **Render** en el historial HTTP, Replay y resultados de Fuzzer dibuja
HTML e imágenes en un marco aislado (sandbox), con scripts, formularios, enlaces
y acceso a red desactivados.
**Settings ▸ Display ▸ Load images, styles and fonts in Render** permite obtener
las imágenes, hojas de estilo y fuentes que referencia la página a través de
Sniper y de la cadena de proxy. Esas peticiones van al destino y a cualquier
otro host que mencione la página, y el historial HTTP no las registra. Los
scripts nunca se ejecutan.

## Hallazgos en el historial

Con **Findings** activado en HTTP (o **Mark in HTTP** en Findings), las
peticiones con algún hallazgo muestran una insignia de severidad en Notes, un
tinte de fila (Settings ▸ Display) que el filtro de color puede agrupar y la
evidencia resaltada. Una nota o etiqueta de color que pongas tú tiene prioridad.

## Confiar en la CA y qué implica

Sniper lee HTTPS terminando TLS. Crea una CA raíz en el primer arranque, la
guarda en el directorio de datos y firma un certificado para cada host a medida
que llega el tráfico. Descarga la raíz desde el host interno del proxy, `sniper`:

```bash
curl -s -x http://127.0.0.1:18902 http://sniper/cert/root.pem -o /tmp/sniper-doc-root-ca.pem
openssl x509 -in /tmp/sniper-doc-root-ca.pem -noout -subject -issuer -dates
```

En un navegador conectado al proxy, `http://sniper` (o `https://sniper`) ofrece
los botones **Download PEM** y **Download DER**. DER también está en
`http://sniper/cert/root.der` y en `/api/certificates/root.der` en la API local.
En la interfaz de escritorio, **Settings ▸ Runtime ▸ Certificate authority ▸ Open folder** abre la carpeta
con los archivos.

Una máquina que confía en esa raíz acepta certificados para *cualquier* host de
quien tenga la clave privada, y esa clave se guarda sin cifrar en tu directorio
de datos. Confía en ella solo en la máquina de pruebas y elimínala cuando
termines.

Un cliente que no confíe en la raíz falla; curl muestra
`SSL certificate problem: self signed certificate in certificate chain`.
`--cacert /tmp/sniper-doc-root-ca.pem` confía en la raíz solo para ese comando
curl. Las peticiones HTTPS descifradas aparecen en el historial como cualquier
otra, junto a una fila `CONNECT` por el túnel.

## Filtrar por Scope

En la UI, la pestaña **Scope** muestra una lista de inclusión y otra de
exclusión junto a los hosts y rutas capturados. El botón **In scope** sobre el
historial HTTP filtra la tabla al Scope. Desde la CLI:

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  scope set-scope --pattern '127.0.0.1' --dry-run
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  scope set-scope --pattern '127.0.0.1' --yes
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact scope get-scope
```

Todo comando de escritura acepta `--dry-run`: imprime la llamada a la API que
haría, marca la salida con `"dry_run":true` y no cambia nada. `--yes` la aplica.

Scope solo compara hosts:

- `*.example.com` coincide con el dominio y todo lo que cuelga de él.
- `log-*.example.com` es un glob.
- `api.example.com` es coincidencia exacta.
- El puerto o la ruta en un patrón se descartan: `127.0.0.1:18911/api/*` se
  guarda como `127.0.0.1`.
- Un nombre que no es ASCII se guarda como lo envía un navegador:
  `bücher.example.com` como `xn--bcher-kva.example.com`.
- Una línea puede llevar varios hosts, separados por comas o espacios.
- Se rechaza una línea que no nombra ningún host, y también una red como
  `192.0.2.0/24`. En ese caso no se guarda nada.

La API acepta la vista acotada como `in_scope_only`, pero `capture http list` no
tiene esa opción; filtra con `--host`.

## Reenviar una petición con cambios

En la UI, haz clic derecho en una fila del historial, elige **Send to Replay**
(⌘R), edita la petición en bruto en la pestaña Replay y pulsa **Send**. La CLI
sigue los mismos tres pasos:

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  replay open --transaction-id <transaction-id> --yes

printf 'GET /api/orders?status=closed HTTP/1.1\r\nhost: 127.0.0.1:18911\r\naccept: */*\r\n\r\n' \
  > /tmp/sniper-doc-http-replay.txt
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  replay update --tab-id <tab-id> --request-file /tmp/sniper-doc-http-replay.txt --yes

./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  replay send --tab-id <tab-id> --yes
```

`replay open` devuelve la pestaña con su `id` y el destino tomado de la captura,
y la UI muestra esa misma pestaña. Cada envío añade una nueva fila al historial.

Un cuerpo que no sea texto, como un archivo en una subida multipart, se muestra
con un carácter por byte en Replay e Intercept, igual que la vista Raw de Burp.
Cambia `filename="a.png"` en su sitio y todos los bytes que no toques se enviarán
tal cual. **Import cURL**, en una pestaña Replay vacía y en el menú de pestaña,
lee formularios `-F`. No lee archivos locales, así que cualquier parte dada como
`@file` o `<file` queda vacía.

`--host`, `--port` y `--scheme` en `replay open` y `replay update` cambian el
destino al que va la petición sin tocar su cabecera `Host:`. Una petición cuyo
`Host:` es una dirección IP llega a otro destino solo por HTTP/1.1.

Una petición leída con `--request-file` o `--stdin` no tiene esquema propio.
`--scheme`, o el esquema de una URL pasada a `--host`, lo fija y no cuenta como
sobrescritura. Una petición así puede ir a `127.0.0.1` por HTTP en claro si
`--host` y `--port` coinciden con su cabecera `Host:`.

`--label` en `replay open` y `replay update` nombra la pestaña, para que un
agente que envía varias peticiones marque qué prueba cada una:
`replay update --tab-id <tab-id> --label "closed orders" --yes`. `--label ""`
borra el nombre. Una actualización solo de etiqueta también funciona en una
pestaña WebSocket guardada y no envía ninguna petición. Las etiquetas colapsan
espacios y tienen un límite de 80 caracteres. Usar `--label` junto con opciones
de petición o destino requiere una pestaña HTTP.

`--group` en los mismos comandos pone la pestaña en el grupo con ese nombre, y un
nombre nuevo crea uno: `replay open --request-file login.txt --group "login" --yes`.
`--group ""` la saca. Requiere una pestaña HTTP. En la app, haz clic derecho en
una pestaña para moverla a un grupo, o arrástrala dentro, y haz clic en el nombre
del grupo para plegarlo. Cmd+clic (Ctrl+clic en Windows y Linux) o Mayús+clic
selecciona varias pestañas para moverlas juntas.

## Dónde viven las sesiones en disco

Cada sesión guarda su propio tráfico capturado, Scope, pestañas de Replay y
ajustes. Las sesiones se almacenan bajo el directorio de datos: `~/.sniper` por
defecto, o lo que indique `SNIPER_DATA_DIR`. `session list` muestra el
`storage_path` de cada sesión. Una sesión nueva empieza vacía y pasa a ser la
activa de inmediato. La lista de sesiones a la izquierda de cada herramienta abre
una sesión con un clic; el botón en el extremo izquierdo de la barra superior la
oculta. Para renombrar una sesión, haz doble clic sobre su nombre en la pantalla
Session, o clic derecho en la lista y elige Rename session y pulsa Enter, o
ejecuta `session rename --id <id> --name <name> --yes`.

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact session list
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  session create --name 'orders-api' --yes
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact session switch --id <id> --yes
```

El directorio de datos contiene `certificates/`, `sessions/`,
`runtime-state.json`, `startup-settings.json` y `ui-settings.json`. Cada
directorio de sesión contiene `snapshot.json`, `state.json`, `workspace.json`,
`transactions.ndjson`, `transactions.meta.ndjson` y dos archivos `.journal`.
Sniper lee los cuerpos desde `transactions.ndjson` por desplazamiento en bytes,
así que no edites estos archivos mientras Sniper esté en ejecución.

## Qué devuelve la CLI

Las capturas se guardan tal como se enviaron y nada las redacta.
`capture http get` devuelve cookies, cabeceras `Authorization` y cuerpos de
petición a cualquier destino al que redirijas su salida: un archivo de log, un
fragmento pegado o un agente de programación. Tú decides qué sale de tu máquina.

La API local no tiene autenticación en su escucha loopback por defecto, así que
cualquier proceso ejecutado con tu usuario puede leer la captura. Si
`SNIPER_UI_ADDR` escucha fuera de loopback, los clientes de otros equipos
necesitan el token inicial de un solo uso que Sniper imprime al arrancar.

Sin `--api`, `sniper-cli` se conecta a la instancia indicada en
`runtime-state.json` dentro del directorio de datos por defecto, que puede no
ser la que iniciaste. Pasa `--api` cuando haya más de una instancia en marcha.

## Qué no hace esto

- Sniper solo captura clientes que usen el proxy.
- Las aplicaciones con fijación de certificados (certificate pinning) rechazan
  la raíz de Sniper. Añade sus hosts a **TLS passthrough** en
  **Capture ▸ Settings** para tunelizar su tráfico sin leerlo. **hosts not
  read**, junto al número de peticiones del historial HTTP, lista los hosts cuya
  aplicación rechazó el certificado o cortó la conexión, con un botón para
  dejar pasar cada uno. `sniper-cli capture http unread` da la misma lista.
- La ruta MITM habla HTTP/1.1 con el cliente, salvo con uno que solo ofrece
  HTTP/2, como los clientes gRPC. Así que no es la herramienta adecuada para
  problemas específicos de HTTP/2 de un navegador.
- `sniper-cli manifest` lista todo lo que cubre la CLI. El filtro de historial
  por Scope y la pestaña Tools no están ahí.
- Los hallazgos vienen de un análisis pasivo del tráfico que ya circuló; nada
  rastrea ni sondea un objetivo por su cuenta. Cada problema se lista una vez
  por host, endpoint o valor, y enlaza a la primera petición donde apareció.

## Limpieza

Detén la instancia temporal y borra su `SNIPER_DATA_DIR`, que contiene sus
capturas, CA raíz y archivos de sesión. Algunos comandos escriben fuera de él:
`sniper-cli skills install` escribe en los directorios de skills de Claude y
Codex, y `SNIPER_INSTALL_CLI_PATH=1` modifica tu perfil de shell.
