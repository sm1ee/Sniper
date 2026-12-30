# Depuración de HTTP con Sniper

<!-- {% raw %} so that Pages shows two braces as they are -->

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
  historial. Por defecto, Chromium conecta con `localhost` y `127.0.0.1` directamente, sin el proxy.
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
`--fresh`. Sniper copia inicios de sesión de sus otros
perfiles solo mientras **Share sign-ins** está activado. Si un sitio vuelve a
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

#### Cómo se controla cada uno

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
antes cualquier otro Aside o no se capturará nada. El tráfico hacia el daemon
compartido de Aside (`127.0.0.1:21420`) va directo, sin pasar por el proxy, para
mantener su cuenta y su gestor de contraseñas fuera del historial. En el primer
arranque de un perfil Aside no muestra la página solicitada; abrirlo de nuevo sí
la muestra.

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
- Un navegador nuevo también contacta con su fabricante (actualizaciones, el
  estado de su propio inicio de sesión), sobre todo en el primer arranque de un
  perfil nuevo. Sniper lo inicia sin la mayor parte de ese tráfico, y la lista
  de HTTP oculta el resto: desmarca **Hide browser requests** en **Filter** para
  verlo. Las cabeceras de esas peticiones indican que no las hizo ninguna
  página. Por HTTP en claro el navegador omite esas cabeceras, así que unas
  pocas siguen apareciendo. Las que van a un host incluido en tu Scope se
  muestran siempre, igual que las de una app Electron.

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

## Conectar un host a otro servidor

Para probar un servidor de staging, o el origen que hay detrás de un CDN, con el
nombre del sitio, añade el host en **Connect elsewhere**, en **Capture →
Settings**. Indica un host como en Scope, por ejemplo `app.example.com` o
`*.example.com`, y el servidor al que conectarse, como `192.0.2.10` o
`staging.example.com:8443`. Si no das un puerto, se mantiene el de la petición.
Cuenta la primera entrada que coincide con el host, y el servidor que indica no
se vuelve a buscar en la lista.

Solo cambia la conexión, y cambia para todo lo que envía la sesión. `Host`, el
nombre en TLS y la comprobación del certificado siguen siendo los del host. La
fila en HTTP conserva también el host y lleva una nota como
`Connected to 192.0.2.10:8443`, igual que una pestaña WebSocket de Replay y un
trabajo de Recon. Scope también se aplica al host original. Con **Proxy chain**
activado, Sniper pide a ese proxy un túnel hasta el servidor nuevo, incluso para
HTTP en claro, y compara **Connect directly to** con ese servidor. Los listeners
TCP conservan su destino.

```bash
sniper-cli capture connect-elsewhere set --entry app.example.com=192.0.2.10 --yes
sniper-cli capture connect-elsewhere get
```

`set` reemplaza la lista, `--entry` se puede repetir y `--clear` la vacía.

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
`--status-range`, `--mime`, `--since`, `--hide-browser-requests` y `--query`,
además de `--page` para metadatos de paginación. `--query` solo busca en
metadatos de petición: método, host, ruta, estado y tipo MIME. Para buscar un
valor en cabeceras o cuerpos, usa `search`:

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http search --value A-1 --side request-body
```

Las coincidencias se agrupan por transacción, cada una con `side`, `offset` y
`context`. Un resultado vacío solo significa que el valor no existe cuando
`complete` es `true`. En caso contrario, `stopped_by` indica si se agotó
`--max-matches` o `--byte-budget`; la búsqueda empieza por las transacciones más
recientes. `unsearchable` cuenta las transacciones cuyo cuerpo no se pudo leer,
y `partly_searched` las que tienen un cuerpo cortado en el límite de captura o
aún comprimido. En `side`, `url` es la URL completa, con esquema y host.

En la interfaz, selecciona un valor de 4 a 200 caracteres en una petición o una
respuesta y elige **Find "…"** en el menú contextual. Se listan todas las
peticiones que contienen el valor, también en el cuerpo, entre las que dejan
pasar tus filtros. **First in #4**, junto al recuento, lleva a la más antigua, y
así sabes de dónde salió el valor. Un cuerpo cortado o que no se pudo leer no
entra en la búsqueda, y el tooltip del botón lo indica. Si hay demasiadas
coincidencias, el botón no aparece.

## Importar un archivo

**⋯ ▸ Import…** en HTTP importa las peticiones de un archivo HAR o de **Save
items** de Burp (XML), hasta 64 MiB. Cada una pasa a ser una fila con su propia
hora y la nota `Imported`, y Findings, Map y la búsqueda la tratan como una
capturada. Una entrada sin respuesta queda como una fila sin respuesta, y las
que no se pueden leer se cuentan en el mensaje. No se envía nada. Desde la CLI,
usa `--dry-run` para ver antes qué entraría:

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 capture http import traffic.har --yes
```

No se leen los mensajes de un WebSocket en un archivo HAR ni los nombres de
zonas horarias que solo conoce Java: una hora con una de esas zonas se toma como
hora de este equipo.

**Import…** también acepta una definición de API: OpenAPI 3, Swagger 2.0 o una
colección de Postman, en JSON o YAML. Sus endpoints aparecen en **Map ▸ APIs ▸
Not called**
([Service Map](../../integrations/service-map.md#api-lists-and-parameters), en
inglés). Si el archivo no dice en qué host está la API, Sniper pide la dirección
base (`--base` en la CLI). También acepta un esquema GraphQL, el JSON con que un
servidor responde a una introspección, y pide la dirección de su GraphQL.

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
`content_decoded`. Las capturas de versiones anteriores a la 0.3.3 conservan
sus vistas previas; vuelve a capturar el tráfico para ver el resto.

## Leer el código fuente original

Un source map que contiene el código de la aplicación, o un script que lleva uno
así dentro, tiene en HTTP una pestaña **Sources** junto a Pretty y Raw. Lista
los archivos de la aplicación y muestra el que elijas; las bibliotecas aparecen
al activar un interruptor. `↑` y `↓` recorren la lista, y la búsqueda situada
bajo el panel busca en el archivo abierto. Si un cuerpo pasa de 10 MB, Pretty,
Raw y Hex muestran los primeros 10 MB. Desde la CLI, `--sources` lista los
archivos y `--source` imprime uno:

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http get --id <transaction-id> --sources
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http get --id <transaction-id> --source src/api/orders.ts
```

Un navegador solo pide un source map mientras tiene abiertas las herramientas de
desarrollo. **Map ▸ APIs ▸ Not called ▸ Get them**, o
`scope service-map get-scripts`, obtiene los de los scripts capturados.

## Comparar dos respuestas

Para ver en qué difieren las respuestas de dos transacciones, indica primero la
más antigua:

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http compare <transaction-id> <other-transaction-id>
```

`changes` lista el estado, las cabeceras por nombre y el cuerpo: por campo si
ambos son JSON (`orders[2].owner`), por palabra si son texto y por tamaño si son
bytes. Las cabeceras que llegaron después del cuerpo, como `grpc-status`,
figuran como `trailer`. `old` o `new` falta cuando un valor apareció o
desapareció. `real` cuenta los cambios. Un valor que cambia por sí solo, como
una hora, un UUID, un valor aleatorio largo o una cabecera `Date`, está en la
lista con `"noise": true` y no se cuenta. `stopped` indica por qué puede haber
más cambios: `cut_body`, `long_body` o `many_changes`.

## Renderizar una respuesta

La pestaña **Render** en el historial HTTP, Replay y resultados de Fuzzer dibuja
HTML e imágenes en un marco aislado (sandbox), con scripts, formularios, enlaces
y acceso a red desactivados.
**Settings ▸ Display ▸ Load images, styles and fonts in Render** permite obtener
las imágenes, hojas de estilo y fuentes que referencia la página a través de
Sniper y de la cadena de proxy. Esas peticiones van al destino y a cualquier
otro host que mencione la página, pero no a tu servidor OAST, y el historial
HTTP no las registra. Los scripts nunca se ejecutan.

<a id="findings-in-the-history"></a>
## Hallazgos en el historial

Con **⋯ ▸ Mark findings** activado en HTTP (o **Mark in HTTP** en Findings), las
peticiones con algún hallazgo muestran una insignia de severidad en Notes, un
tinte de fila (Settings ▸ Display) que el filtro de color puede agrupar y la
evidencia resaltada. Una nota o etiqueta de color que pongas tú tiene prioridad.

En la lista de Findings, un mismo problema en un host ocupa una sola fila, sin
importar en cuántas rutas se encontró: `×42` indica cuántas. Pulsa el número, o
`→` con la fila seleccionada, para desplegarlas debajo, y `←` para plegarlas. La
fila muestra el hallazgo más grave y, entre los igual de graves, el más
reciente. Lo que añade el agente o añades tú nunca se agrupa.

[El escáner pasivo](../../integrations/passive-scanner.md) (en inglés) explica
qué se lista, como código fuente, archivos de configuración con una contraseña o
archivos del sistema que entregó un servidor.

**Error messages** es lo que dice un servidor cuando falla. La severidad depende
de lo que se puede hacer con ello:

| Severidad | Qué había en la respuesta |
| --- | --- |
| High | Una consola que ejecuta código (Werkzeug, Rails, Struts en modo de desarrollo), o una página con las peticiones de otros visitantes (`trace.axd`, ELMAH, el profiler de Symfony) |
| Medium | La página de un framework con el código fuente alrededor del error, una barra de herramientas para desarrolladores, un servidor de desarrollo (Vite, webpack, Next.js), un stack trace, o un error de una base de datos o de un motor de plantillas |
| Low | Un mensaje de error con una ruta del servidor |

Un error que dice que no se pudo abrir un archivo nombrado en la petición es
Medium, y el hallazgo indica el parámetro. Un artículo, una incidencia o un
asistente que solo muestra un texto así no recibe ningún hallazgo, y tampoco una
página que devuelve lo que envió la petición.

**Hide**, o `Delete`, saca de la lista, del recuento y de las marcas en HTTP un
hallazgo que aquí no significa nada; en una fila plegada, todos los que
contiene. **Rescan** no lo recupera. **⋯ ▸ Hidden** lista los ocultos, con
**Show again**. **Clear findings** los olvida.

**Copy report**, en el menú de una fila, redacta el hallazgo en Markdown para un
programa de bug bounty: qué falla, la petición que hay que enviar, la parte de
la respuesta que lo demuestra y el resultado del último **Retest**. En una fila
plegada los incluye todos, hasta 100. Las credenciales de inicio de sesión se
sustituyen por `[hidden]`, igual que un token o una contraseña que el sitio dejó
a la vista: `ghp_[hidden]` indica de qué tipo era. Lee el resto antes de
enviárselo a alguien.

**Add finding…**, en el menú de una petición en HTTP o en Replay, sirve para
anotar un hallazgo tuyo.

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

## Solo lo que envía un clic

Pulsa **⌘E** (**Ctrl+E** en Windows y Linux) en el historial HTTP, o marca **New
from now** en **Filter**, y después haz clic en la página. La lista muestra solo
las peticiones que empezaron después de ese momento, junto a **Since 21:40**.
Pulsa de nuevo para volver a empezar, y Esc o su × para terminar. Cada sesión
conserva su propio momento hasta que se cierra la ventana. Desde la CLI,
`capture http list --since` acepta una hora o `30s`.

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
(⌘R), edita la petición en bruto en la pestaña Replay y pulsa **Send**. A partir
del segundo envío, **Changes**, sobre la respuesta, marca lo que difiere de la
respuesta anterior; su menú permite comparar con la primera. La CLI sigue los
mismos tres pasos:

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

El texto en un juego de caracteres que nombra `Content-Type`, como
`text/plain; charset=euc-kr`, se muestra como texto en Replay, Intercept, el
Fuzzer y Sequence, y se envía en ese juego. Un carácter que no existe en él se
envía en UTF-8, y un mensaje indica cuál es. Un payload del Fuzzer entra en un
cuerpo así como UTF-8.

`--host`, `--port` y `--scheme` en `replay open` y `replay update` cambian el
destino al que va la petición sin tocar su cabecera `Host:`. Con `--host`, igual
que con un servidor en los campos de una pestaña Replay, la petición puede no
llevar `Host:`, llevarlo vacío o llevar uno que no nombra ningún servidor. Lo
mismo vale para `fuzzer set-template` y el Fuzzer.

Una petición leída con `--request-file` o `--stdin` no tiene esquema propio.
`--scheme`, o el esquema de una URL pasada a `--host`, lo fija y no cuenta como
sobrescritura. Sin ninguno de los dos va por HTTPS, sea cual sea el puerto. Una
petición así puede ir a `127.0.0.1` por HTTP en claro si `--host` y `--port`
coinciden con su cabecera `Host:`.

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

### Enviar otro Host

Para ver qué hace un servidor con un `Host` que no es el suyo, cambia la
cabecera: en Replay, el Fuzzer o Sequence, en una petición retenida en Intercept
o con una regla Replace. La petición sigue yendo a su servidor, con el nombre de
ese servidor en TLS; solo cambia `Host`. En HTTP/2 se llama `:authority`. HTTP
lista la petición bajo el servidor, y su detalle muestra el `Host` que salió.
Una regla que añade un segundo `Host` envía los dos; por HTTP/2 solo sale el
primero, y la fila lo indica.

Por HTTPS, un destino que es una dirección IP se trata de otra forma: TLS pide
entonces el nombre que hay en `Host`. Así se pide un sitio al servidor que está
detrás de un CDN. Una pestaña WebSocket hace lo mismo.

Una pestaña WebSocket envía sus **Handshake headers** tal como las escribiste,
cada una con un espacio después de los dos puntos. Sniper no lee frames
comprimidos, así que omite `Sec-WebSocket-Extensions`, y añade las cabeceras que
hacen el upgrade, como `Sec-WebSocket-Key`, si faltan. La pestaña indica debajo
de las cabeceras qué cambió.

### Peticiones en el mismo momento

Un cupón de un solo uso puede canjearse dos veces si dos peticiones coinciden
entre la comprobación y la escritura. **Send at once…**, en el menú junto a
**Send**, envía la petición de la pestaña entre 2 y 50 veces, 20 si no indicas
otra cosa. La misma opción en el menú de un grupo de pestañas envía cada una de
ellas una vez. Desde la CLI:

```bash
sniper-cli replay at-once --tab-id <tab-id> --count 20 --dry-run
sniper-cli replay at-once --group "checkout" --dry-run
```

Sniper retiene el final de cada petición hasta que todas las demás están listas
y entonces suelta los finales: por HTTP/2, los últimos frames en una sola
escritura sobre una conexión; por HTTP/1.1, el último byte de cada conexión. Un
servidor que admite menos peticiones HTTP/2 a la vez no recibe más que esas, y
el resultado lo indica. Las respuestas se cuentan por tipo, como
`18 × 200, 2 × 409`; pulsa un tipo para abrir una de sus filas en HTTP. Un final
que espera 10 segundos sale sin los demás.

### Enviar como otro usuario

Inicia sesión como el usuario B en un navegador con su propia sesión de Sniper,
haz clic derecho en una de esas peticiones en el historial HTTP y elige **Save
sign-in…**. La cookie y las cabeceras de inicio de sesión de esa petición
reciben un nombre, para el host al que fue. Para añadir otro host, guarda de
nuevo ese nombre desde una petición a ese host. Un nombre pertenece a la sesión
desde la que se guardó, y todas las sesiones pueden usarlo.

En Replay, haz clic derecho en la petición, en Pretty o Raw: **Sign in as**
lista los nombres guardados para su host, y **Signed out** quita la cookie y las
cabeceras de inicio de sesión. Cuando aparezca `user B looks signed out` sobre
una respuesta, inicia sesión otra vez en el navegador de esa sesión y pulsa
**Update**. Sniper solo pone un inicio de sesión en peticiones a un host para el
que se guardó. Los valores están en la carpeta de la sesión y se borran con
ella.

Un inicio de sesión con un token que nombra su cuenta (un JWT) sigue por sí solo
al navegador de esa sesión: cuando el navegador recibe un token nuevo, lo lleva
la siguiente petición en la que Sniper pone ese inicio de sesión, también a
mitad de un ataque del Fuzzer o de una comprobación. Cualquier otro inicio de
sesión, y un valor que hayas reescrito tú, queda como está hasta que lo cambies.

```bash
sniper-cli sign-in save --request <id> --name "user B" --session-id <session-id> --yes
sniper-cli replay open --transaction-id <transaction-id> --sign-in "user B" --yes
```

`capture http replay`, `replay open`, `replay update` y `fuzzer set-template`
aceptan `--sign-in <name>` o `--signed-out`. `sign-in list` muestra los nombres,
los hosts y los nombres de las cabeceras, nunca los valores.

### Distinguir las peticiones GraphQL

Un servicio GraphQL responde a todo en una sola ruta, así que el historial HTTP
añade el nombre de la operación: `/graphql · query GetOrder`, o
`/graphql · query GetOrder +3` para un lote con otras tres. El campo de búsqueda
encuentra ese nombre, y **Map ▸ APIs** tiene una fila por operación. Una
operación sin nombre se identifica por sus campos, como `query {order, me}`. Las
peticiones que capturó una versión anterior no llevan nombre.

### Comprobar quién más recibe lo mismo

Recorre un servicio como un usuario, haz clic derecho en una petición del
historial HTTP y elige **Check ▸ Check access…**, solo para ella o para todas las que se
muestran. Marca los inicios de sesión guardados para sus hosts, **Signed out** o
ambos. La línea de abajo cuenta lo que se enviaría; no sale nada hasta que
pulsas **Check**.

Cada endpoint se envía una vez por cada opción marcada y dos veces tal como se
capturó. Lo que difiere entre esas dos cambia por sí solo y no se cuenta. **Scan
▸ Access** muestra una columna por cuenta:

| Veredicto | La respuesta |
| --- | --- |
| **Same** | La del dueño, con el mismo estado y sin ninguna diferencia que cuente |
| **Different** | Un 2xx con otros datos, como los que da `/me` |
| **Refused** | 401, 403, una página de inicio de sesión, un 404 o 405 donde el dueño recibe un 2xx, o un error de GraphQL sin datos |
| **Unclear** | Todo lo demás: ninguna respuesta, o una cortada, demasiado grande o vacía |

Una fila destaca cuando una cuenta recibe **Same** y sin sesión iniciada no se
obtienen los datos: **Refused**, **Different**, o cualquier redirección o 4xx
que no sea 429. Es una pista: puede que los datos sean para todos los usuarios.
Si sin sesión iniciada también sale **Same**, o **Unclear** porque es casi lo
mismo, la página es pública: los enlaces de su encabezado cambian cuando alguien
inicia sesión. Pulsa una celda para ver las dos respuestas con los cambios
marcados.

Solo salen GET, HEAD y consultas GraphQL, una petición por endpoint: la más
reciente que recibió un 2xx. Cada operación GraphQL es un endpoint, sean cuales
sean sus variables. Si también pidieron ese endpoint cuentas guardadas, sale la
petición más reciente de cada una. Un valor como el de `route=` o `action=`
elige una página, así que cada uno es un endpoint.

Quedan fuera los archivos estáticos, los WebSockets, las rutas que cierran la
sesión, las mutaciones y suscripciones de GraphQL, un POST de GraphQL sin su
texto (una consulta persistida que solo envía un hash), las URLs con una clave o
un código de un solo uso, los hosts fuera del Scope y las peticiones sin inicio
de sesión. Con **Signed out** desmarcado, también los hosts para los que no se
guardó ninguna de las cuentas. Tampoco salen los intentos del Fuzzer, de un
escaneo de plantillas o de una comprobación de Sniper que no recibieron un 2xx,
ni los nombres aleatorios de **Through a cache**, salvo que compruebes una de
esas peticiones por separado.

Al dueño no se le pregunta dos veces. Sniper reconoce una cuenta guardada por
sus valores, por una parte de ellos que no tiene ninguna otra cuenta guardada,
como la cookie de una página sin `Authorization`, o por un token (JWT) que
nombra la misma cuenta, como el anterior a una renovación. Los valores que tenía
antes de un **Update** también valen si a su lado había un token así. Una fila
sin nombre junto a **Owner** puede ser de una cuenta que también marcaste, así
que mira de quién son los datos. Cuando el dueño parece tener la sesión cerrada,
no recibe un 2xx o recibe un error de GraphQL, la fila lo indica y no se
pregunta a nadie más. Cada sesión conserva sus últimas 20 comprobaciones, o
menos si suman más de 5000 endpoints. Las peticiones están en el historial HTTP.

```bash
sniper-cli access check --host app.example.com --as "user B" --signed-out --dry-run
sniper-cli access check --host app.example.com --as "user B" --signed-out --yes
sniper-cli access show --id <check-id>
```

Aquí `--dry-run` pide a Sniper los recuentos, los hosts y las cuentas que les
corresponden.

**Through a cache** comprueba si una caché guarda la página del dueño donde
cualquiera puede leerla. Si la aplicación lee `/me;x.css` como `/me` y el CDN
guarda lo que termina como una hoja de estilos, quien sigue un enlace así deja
allí su página. La casilla solo aparece cuando una respuesta capturada del host
tiene `Age`, `X-Cache`, `X-Cache-Status` o `CF-Cache-Status`. Pregunta sin
sesión iniciada, solo con GET, y solo por los endpoints que no dieron los datos
sin sesión en la dirección normal:

1. Como el dueño, en una forma de la dirección con un nombre aleatorio:
   `/me/<name>.css`, lo mismo con `;`, `%3b`, `%0a`, `%00`, `%23` o `%3f`
   delante del nombre, y `/share/%2f..%2fme?<name>` cuando los aciertos
   capturados muestran que la caché guarda `/share/`.
2. Sin sesión iniciada, en la misma dirección, si volvieron los datos del dueño.
3. Si esa también obtuvo los datos, sin sesión iniciada con un nombre nuevo que
   el dueño nunca pidió.

La columna **Cache** dice **Same**, y la fila destaca, solo cuando la segunda
obtiene los datos y la tercera no: `Anybody can read it at /me;<name>.css`. Si
la tercera también los obtiene, no hace falta ninguna caché, así que es
**Unclear**: `Open to anybody under this form`. `X-Cache: HIT` no demuestra
nada, porque una página de inicio de sesión también se puede guardar. El primer
endpoint de cada primer tramo de la ruta usa hasta 17 peticiones, y los demás de
ese tramo prueban solo las formas que el primero no descarta. Una forma cuya
respuesta dice demasiado poco para juzgarla se prueba de nuevo. Si todas quedan
descartadas, lo indica el tooltip del guion. La línea del diálogo cuenta el
máximo posible.

Un acierto deja una copia de la página en la caché con su nombre aleatorio, así
que usa una cuenta de prueba.

```bash
sniper-cli access check --host app.example.com --through-cache --dry-run
sniper-cli access check --host app.example.com --through-cache --yes
```

### Comprobar si un cambio tuvo efecto

Un 200 no demuestra que el usuario B cambiara un pedido del usuario A: hay
servidores que ignoran la escritura y responden 200, y otros que la hacen y
responden 404. **Check change…**, en el menú junto a **Send**, lo comprueba con
la cuenta del dueño. Está disponible para POST, PUT, PATCH y DELETE.

Escribe en la pestaña Replay los valores que quieres enviar. **Send as** es un
inicio de sesión guardado para el host, **Signed out**, o **As written** para un
campo que añadiste tú, como `is_admin`. **Look at** es un GET que muestra el
objeto: primero los más recientes en HTTP de la misma ruta y luego los de la
ruta superior. Los de la cuenta de **Send as** no se listan: lo que esa cuenta
ya podía ver no dice nada de lo que pertenece a otra. Si no hay ninguno, abre la
página que lo muestra.

**Send** hace dos lecturas como el dueño, envía la escritura una vez y vuelve a
leer. Si esa lectura no muestra ningún cambio, otra dos segundos después tiene
que coincidir antes de que el resultado sea **Unchanged**. La escritura nunca
sale por segunda vez, tampoco cuando no llega respuesta. Si la primera lectura
no es un 2xx completo, o parece hecha con la sesión cerrada, la escritura no
sale. Un GET capturado antes de que su dueño volviera a iniciar sesión sale con
el inicio de sesión que hay guardado ahora, y el resultado lo indica.

| Veredicto | Qué significa |
| --- | --- |
| **Changed** | El dueño recibe ahora otra cosa, como `status: "open" → "cancelled"`, o un 404 o 410. Lo que respondió la escritura no cuenta |
| **Unchanged** | La escritura recibió un 2xx, y el dueño recibe lo mismo |
| **Refused** | La escritura recibió 401, 403, 404, 405, una página de inicio de sesión o un error de GraphQL, y el dueño recibe lo mismo |
| **Unclear** | No se puede afirmar nada, y se indica el motivo: solo difieren horas, una lista tiene otro orden, falló la última lectura, la escritura recibió un 202 y el servidor puede hacerla más tarde, o todos los valores enviados ya estaban ahí, también cuando la escritura se rechazó |

Lo que difiere entre las dos primeras lecturas, como un contador de visitas, no
se cuenta. **Changed** indica el valor anterior, pero Sniper no lo restaura.
**Add finding…** empieza un hallazgo con ese resultado. Las credenciales de
inicio de sesión no se muestran. Las peticiones están en el historial HTTP.

```bash
sniper-cli access change --tab-id <tab-id> --as "user B" --dry-run
sniper-cli access change --tab-id <tab-id> --look 118 --as "user B" --yes
```

`--dry-run` lista los GET que sirven de lectura. Sin `--look` se usa el primero.

### Probar formas de evitar un 403

Un 403 viene a menudo de un proxy situado delante de la aplicación. Los dos
pueden leer una misma dirección de forma distinta, y entonces la aplicación
responde a lo que el proxy debía rechazar. Haz clic derecho en un GET o HEAD que
recibió 401 o 403, en el historial HTTP o en **Scan ▸ Access**, y elige **Try
ways around…**. El diálogo indica cuántas peticiones salen como máximo: 52 o
menos.

**Try** envía la petición rechazada, hasta 24 formas de escribirla y otra vez la
petición rechazada, una tras otra y con el mismo inicio de sesión:

- La ruta: `/`, `/.`, `;`, `;.json`, `.json`, `%20` o `%09` al final; `//`,
  `/./`, `/x/..;/` o `/x/%2e%2e/` en lugar de una barra; una letra como `%61` o
  `%2561`; mayúsculas; y `v1` donde tiene una versión posterior.
- `X-Original-URL` y `X-Rewrite-URL` con la ruta, y una petición a `/`.
- Las cabeceras que indican la dirección del cliente, como `X-Forwarded-For`,
  con `127.0.0.1`.

El método, el host y la cabecera `Host` no cambian. Una forma que recibe un 2xx
se prueba también con una ruta que no existe, y solo cuenta si esa recibe otra
cosa. En el caso de las dos cabeceras que llevan la ruta, la ruta inexistente se
pide una vez más: una página que cambia cada vez no dice nada. Por eso no se
listan las páginas de inicio ni las aplicaciones que responden 200 a todo.

| Resultado | Qué significa |
| --- | --- |
| **Same as #118** | La respuesta es la que recibió otro inicio de sesión en #118 |
| En la lista sin esa marca | La petición pasó: un 2xx que ninguna otra ruta recibe. Mira qué muestra |
| `3 answer so for any path` | Una ruta que no existe recibe lo mismo |
| `2 unclear` | Un 5xx, ninguna respuesta, una vacía, una página distinta cada vez o un texto de rechazo con estado 200. `sniper-cli` las nombra |

Cuando alguna forma pasa, la petición rechazada sale hasta ocho veces al final:
si hay varios servidores, puede que uno no rechace nada. Si alguna de ellas no
se rechaza, no hay resultado: el rechazo desapareció por sí solo. Un 429 termina
la comprobación, igual que tres formas seguidas sin respuesta. Las peticiones
están en el historial HTTP.

```bash
sniper-cli access around --request 12 --dry-run
sniper-cli access around --request 12 --yes
```

<a id="checking-the-values-of-a-request"></a>
### Comprobar los valores de una petición

Haz clic derecho en una petición del historial HTTP y elige **Check ▸ Check inputs…**
para ver cuáles de sus valores trata el servidor como algo más que texto. El
diálogo nombra los valores e indica cuántas peticiones salen: tres, y como
máximo 16 por cada valor. El host tiene que estar en Scope.

Los valores son los de la query, los de un formulario y los de JSON, y los ID de
la ruta, 10 como máximo. Quedan fuera las cookies, las cabeceras, las
contraseñas y los tokens anti-CSRF. Por cada valor, **Check** envía, una tras
otra:

| Qué sale | Qué detecta |
| --- | --- |
| `'` y `''`, `"` y `""`, `\` y `\\` | El primero recibe otra respuesta y el segundo no: el valor está entre comillas en una consulta o un script |
| `/0` y `/1` detrás de un número | El servidor calcula el valor, como hace una consulta sin comillas |
| `/*x*/` y `/x*/` detrás de cualquier otro valor | El servidor se salta un comentario, como en `ORDER BY` |
| `x/../1002` en lugar de un ID | El valor se pone en la dirección de otra petición |
| Una suma en `{{ }}`, `${ }`, `#{ }` y `<%= %>` | Un motor de plantillas la calcula |
| `<`, `"` y `'` | Vuelven en la página sin escapar |
| Una dirección de tu servidor OAST, con OAST activado | El servidor abre la dirección o resuelve su host |

Un valor que reacciona se prueba otra vez con otros signos, y tiene que
reaccionar igual cada vez. Para lo que vuelve sin escapar basta una respuesta.
Al final, la petición sale una vez más tal como es, hasta ocho veces si hubo una
reacción. Entonces el valor está en **Findings**, y su línea en el diálogo lo
abre. Si las dos respuestas tienen estados distintos, **Retest** también
funciona, y una comprobación posterior que vuelve a encontrar el fallo pone
**Still there** en lugar de lo que dijo Retest. **Stop** termina la comprobación
sin anotar nada.

Una dirección sale en lugar de un valor que es una URL o un nombre de host, o
cuyo nombre lo sugiere, como `url`, `imageUrl` o `webhook`. Es una petición por
valor, o dos si el nombre lo sugiere y el valor no es una URL, y una más para
toda la comprobación: lleva una dirección donde ninguna aplicación la lee, para
que no cuente un filtro que abre cada dirección que ve. Después, la comprobación
pregunta al servidor OAST por callbacks durante 10 segundos. Un callback HTTP es
un hallazgo High; un callback DNS sin más, uno Low, porque un proxy o una
comprobación de correo también resuelven hosts. Una redirección a la dirección
no cuenta, ni tampoco una llamada que pasó por Sniper desde este equipo, como la
de un navegador que muestra la página. Un callback que llega más tarde está en
**Capture ▸ OAST**, con la petición que lo causó. **Retest** no puede comprobar
un hallazgo así: elige **Check inputs…** otra vez. Con OAST desactivado, el
diálogo indica qué valores no se probaron.

`2 values unclear` significa que no se anota nada, por ejemplo porque la página
cambia por sí sola. Un 403 o 406 ante un signo cuenta como un filtro, no como la
aplicación. Un 429 o 503 termina la comprobación, igual que tres peticiones
seguidas sin respuesta.

En un POST, PUT, PATCH o DELETE, cada petición puede cambiar datos, hasta 163
veces, o 184 con direcciones. El diálogo lo advierte antes de que pulses
**Check**.

```bash
sniper-cli findings check-inputs --request 12 --dry-run
sniper-cli findings check-inputs --request 12 --yes
sniper-cli findings check-inputs --request 14 --can-change --yes
```

<a id="guessing-parameters"></a>
### Adivinar parámetros

Un endpoint puede aceptar parámetros que no muestra ninguna página, script ni
respuesta, como `debug` o `include_deleted`. Para buscarlos, haz clic derecho en
un GET o HEAD del historial HTTP y elige **Check ▸ Guess parameters…**. Elige **Query**
o **Headers**: el diálogo indica cuántos nombres salen y en cuántas peticiones.
El host tiene que estar en Scope.

Con **Query** salen primero los nombres de esta sesión: los parámetros que
aceptan otros endpoints del sitio y los campos de sus respuestas JSON. Después
van unos 1450 que las aplicaciones suelen tener. **Headers** tiene unos 100 que
leen servidores y frameworks, como `X-Forwarded-Host`. Quedan fuera los nombres
que inician sesión y los que indican qué hacer, como `delete`.

Cada petición lleva muchos nombres, cada uno con un valor aleatorio como
`7-k3f0a9c41b7d2e85`. Si la respuesta es otra, Sniper divide el grupo por la
mitad hasta que queda un nombre. Ese nombre tiene que hacer lo mismo cinco
veces, junto a uno inventado que no hace nada. Entonces el diálogo dice una de
estas dos cosas:

- `include_deleted changes the answer`
- `lang comes back in the page`: su valor aparece en la página, así que mira
  cómo se escapa

Cada línea abre la petición en el historial HTTP. **Findings** tiene un
hallazgo Info para el endpoint, con todos los nombres, y otro para sus cabeceras.
Una ejecución posterior lo reemplaza. Si no se encuentra nada, no se anota nada. Los nombres que solo
hacen algo juntos no se indican: el resultado dice que puede haberlos.

Si una página cambia por sí sola, como la que lleva un anuncio o una lista en
orden aleatorio, no se tienen en cuenta ni lo que cambia ni los números, y el
resultado lo indica. Si se mantiene igual menos de la mitad de la página, solo
se compara su estado. Si un servidor rechaza todo nombre que no conoce, no se
puede encontrar nada. Una página que repite su dirección, o que muestra todo lo
que recibió, no es un obstáculo: un valor solo cuenta como devuelto si aparece
en ella más veces que el de un nombre inventado en la misma petición.

Una petición de **Headers** lleva un nombre aleatorio en la dirección, así que
ninguna caché guarda la respuesta para otros. Un 429 o 503 termina la ejecución,
igual que tres peticiones seguidas sin respuesta, salvo las que averiguan qué
longitud de dirección acepta el servidor. También termina cuando la petición sin
cambios recibe una página distinta de la de antes, como la de un filtro situado
delante: el resultado indica cuántos nombres se habían probado hasta entonces.
**Stop** también la termina.

```bash
sniper-cli findings guess-parameters --request 12 --dry-run
sniper-cli findings guess-parameters --request 12 --yes
sniper-cli findings guess-parameters --request 12 --in headers --yes
```

### Encontrar la petición que causó un callback

Con OAST activado (**Capture ▸ Settings ▸ OAST**), haz clic derecho en la
petición en Replay o en el Fuzzer y elige **Insert OAST payload**: se inserta
uno nuevo en el cursor, o en lugar de la selección. Cuando llegue un callback,
selecciónalo en **Capture ▸ OAST**. Encima de sus datos está la petición que
llevaba el payload, `Sent in #123 POST /api/import`; púlsala para abrirla. Un
payload que se envió más de una vez tiene una línea por cada envío. BOAST da un
solo ID a cada sesión, así que con él se listan todas las peticiones que llevan
alguno de sus payloads.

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
directorio de sesión contiene `snapshot.json`, `state.json`, `workspace.json`, `fuzzer.json`,
`transactions.ndjson`, `transactions.meta.ndjson` y dos archivos `.journal`.
Sniper lee los cuerpos desde `transactions.ndjson` por desplazamiento en bytes,
así que no edites estos archivos mientras Sniper esté en ejecución.

## Qué devuelve la CLI

Las capturas se guardan tal como se enviaron y nada oculta sus datos sensibles.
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
  la raíz de Sniper. Añade sus hosts a **TLS passthrough** en **Capture ▸
  Settings** para tunelizar su tráfico sin leerlo. También vale para un cliente
  que se conecta a una dirección IP, por el nombre que pide en TLS. Una
  dirección en la lista deja pasar todos los nombres que hay en ella, incluso
  uno de **Out of scope**, porque Sniper no lee ese túnel. **hosts not read**,
  junto al número de peticiones del historial HTTP, lista los hosts cuya
  aplicación rechazó el certificado o cortó la conexión, con un botón para dejar
  pasar cada uno. `sniper-cli capture http unread` da la misma lista.
- La ruta MITM habla HTTP/1.1 con el cliente, salvo con uno que solo ofrece
  HTTP/2, como los clientes gRPC. Así que no es la herramienta adecuada para
  problemas específicos de HTTP/2 de un navegador.
- `sniper-cli manifest` lista todo lo que cubre la CLI. El filtro de historial
  por Scope y la pestaña Tools no están ahí.
- Los hallazgos del análisis pasivo vienen del tráfico que ya circuló; nada
  rastrea ni sondea un objetivo por su cuenta. Cada problema se lista una vez
  por host, endpoint o valor, y enlaza a la primera petición donde apareció.

## Limpieza

Detén la instancia temporal y borra su `SNIPER_DATA_DIR`, que contiene sus
capturas, CA raíz y archivos de sesión. Algunos comandos escriben fuera de él:
`sniper-cli skills install` escribe en los directorios de skills de Claude y
Codex, y `SNIPER_INSTALL_CLI_PATH=1` modifica tu perfil de shell.

<!-- {% endraw %} -->
