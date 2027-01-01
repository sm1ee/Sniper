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

Los comandos usan una compilación release: ejecuta antes
`cargo build --release --bins` en una copia del repositorio. Con una copia
instalada, escribe `sniper-cli` en lugar de `./target/release/sniper-cli`, y en
lugar de `./target/release/sniper`, `sniper-server` en macOS y `sniper` en los
demás sistemas.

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
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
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

ThreadingHTTPServer(("127.0.0.1", 18911), Upstream).serve_forever()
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
- Para leer lo que hizo la aplicación sin lo que probó Sniper, desmarca ahí
  **Show requests sent by checks**. La lista deja entonces fuera lo que enviaron
  las comprobaciones, el Fuzzer y Active Scan.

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
`--status-range`, `--mime`, `--since`, `--hide-browser-requests`,
`--hide-sent-by-checks` y `--query`, además de `--page` para metadatos de
paginación. `--query` solo busca en metadatos de petición: método, host, ruta,
estado y tipo MIME. Para buscar un valor en cabeceras o cuerpos, usa `search`:

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http search --value A-1 --side request-body
```

Las coincidencias se agrupan por transacción, cada una con `side`, `offset` y
`context`. Un resultado vacío solo significa que el valor no existe cuando
`complete` es `true`. En caso contrario, `stopped_by` indica si se agotó
`--max-matches` o `--byte-budget`; la búsqueda empieza por las transacciones más
recientes. `unsearchable` cuenta las transacciones cuyo cuerpo no se pudo leer,
y `partly_searched` las que tienen un cuerpo cortado en el límite de captura,
aún comprimido o todavía abierto. En `side`, `url` es la URL completa, con
esquema y host.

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

## Guardar peticiones en un archivo HAR

**Copy or save ▸ Save as HAR**, en el menú de una petición, guarda esa petición
con su respuesta en un archivo HAR 1.2, y **⋯ ▸ Save list as HAR**, todas las
que muestra la lista. Lo que Sniper reconoce como inicio de sesión se sustituye
por `[hidden]`, igual que en un informe copiado: lee el archivo antes de dárselo
a alguien. Un cuerpo en el que no puede buscarlo se omite, y el archivo lo
indica: el que no es texto ni una imagen, un sonido o una fuente tipográfica, el
que pasa de 5 MB y aquel del que un informe no muestra nada. **Save as HAR with
sign-ins** lo guarda todo tal como se capturó. Ninguno de los dos incluye los
túneles CONNECT ni los mensajes de un WebSocket. Desde la CLI, indica los
números de fila de HTTP o usa los filtros de `capture http list`:

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 \
  capture http export --host api.example.com --status-range 5xx --out errors.har
```

## Leer una transacción

Haz clic en una fila de la UI para abrir el panel de detalle. Desde la CLI:

```bash
./target/release/sniper-cli --api http://127.0.0.1:18901 --output compact \
  capture http get --id <transaction-id>
```

En lugar del ID sirve el número de su fila en HTTP, aquí y en los comandos de más
abajo.

La respuesta contiene `method`, `scheme`, `host`, `path`, `status`,
`duration_ms` y los objetos `request` y `response`. Cada uno incluye `headers`,
`body_preview`, `body_size`, `body_encoding`, `content_type` y
`preview_truncated`.

En la UI, **Inspector**, en el borde derecho, lista los valores de la query, de
un formulario y de las cookies, y las cabeceras. Debajo de un valor que es
Base64 de JSON o de texto plano, también un JWT, indica qué contiene. Si solo
es posible que un valor sea Base64, ese texto no aparece.

Un cuerpo gzip con varios miembros se decodifica completo. Una respuesta dañada,
o que termina antes de tiempo, se decodifica hasta donde llega, y una nota lo
indica. Con más de 16 MiB de texto, una respuesta conserva sus bytes
codificados; mientras está abierta, o si se cortó, ves el principio de su texto.
Una petición dañada conserva sus bytes codificados. `body_size` mantiene el
tamaño en red; un cuerpo decodificado añade `decoded_body_size` y
`content_decoded`. Las capturas de versiones anteriores a la 0.3.3 conservan sus
vistas previas; vuelve a capturar el tráfico para ver el resto.

## Leer el código fuente original

Un source map que contiene el código de la aplicación, o un script que lleva uno
así dentro, tiene una pestaña **Sources** junto a Pretty y Raw en HTTP y en
Replay. Lista los archivos de la aplicación y muestra el que elijas; las
bibliotecas aparecen al activar un interruptor. `↑` y `↓` recorren la lista, y
la búsqueda situada bajo el panel busca en el archivo abierto. Si un cuerpo pasa
de 10 MB, Pretty, Raw y Hex muestran los primeros 10 MB. Desde la CLI,
`--sources` lista los archivos y `--source` imprime uno:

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
una hora, un UUID, un nonce, un valor aleatorio largo o una cabecera `Date`,
está en la lista con `"noise": true` y no se cuenta. `stopped` indica por qué
puede haber más cambios: `cut_body`, `long_body` o `many_changes`.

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
**Show again**. **Clear findings** los olvida, y también lo que cambiaste en un
hallazgo.

**Edit…**, en el menú de una fila y en **⋯** junto a su detalle, cambia la
severidad de un hallazgo y añade una nota. El texto de la regla se queda encima
de la nota, con la severidad que dio. En un hallazgo que añadiste tú o el
agente, el título y el texto se cambian de la misma forma. La lista, las marcas
en HTTP y el informe siguen el cambio, y **Rescan** lo conserva. Si la regla o
una comprobación da después otra severidad al hallazgo, se muestra esa, y tu
nota se queda. En un terminal: `sniper-cli findings edit --id <finding-uuid>
--severity low --note "Only staff can reach this page." --yes`.

**Copy report**, en el menú de una fila, redacta el hallazgo en Markdown para un
programa de bug bounty: qué falla, la petición que hay que enviar, la parte de
la respuesta que lo demuestra y el resultado del último **Retest**. Si el
hallazgo tiene un control, el informe también lo incluye, e indica quién envió
cada petición: «What is normal: `GET /orders/1042` as omar gets 404.» En una fila
plegada los incluye todos, hasta 100. Los valores cuyo nombre dice que inician
sesión se sustituyen por `[hidden]`, igual que el código de un enlace que lleva
antes `reset`, `verify`, `activate`, `confirm` o `password` en la ruta, también
en `Referer` y `Location`. Un código que no parece aleatorio se muestra, y
también el de cualquier otro enlace. Lo que se oculta en la petición y en la
respuesta se oculta también en el título y el texto del hallazgo, a partir de 8
caracteres. Si Findings lista en esa respuesta un archivo, un secreto, código
fuente, un error, un comentario o un formulario de contraseña, el informe omite
el cuerpo, porque puede tener más contraseñas, e indica la línea si la regla la
conoce. Lee el resto antes de enviárselo a alguien.

**Add finding…**, en el menú de una petición en HTTP o en Replay, sirve para
anotar un hallazgo tuyo.

<a id="a-finding-that-needs-several-requests"></a>
### Un hallazgo que necesita varias peticiones

Algunos fallos necesitan peticiones antes de la que los muestra: poner algo en
el carrito y después cambiar su precio. Envíalas como una secuencia, haz clic
derecho en el paso en **Results**, o en un texto seleccionado de su respuesta en
HTTP, y elige **Add finding…**. El hallazgo tiene todas las peticiones hasta ese
paso. **Shown by** recibe un texto de la respuesta, y empieza con lo que
seleccionaste.

Con ese texto, el hallazgo tiene **Retest**. Ejecuta la secuencia tal como está
guardada ahora, hasta ese paso, y envía cada petición una sola vez. Si alguna
puede cambiar algo, como un POST, las lista y pregunta antes, y vuelve a
preguntar si mientras tanto se guarda otra vez la secuencia.

| Dice | Qué significa |
| --- | --- |
| Still there | La respuesta del paso tiene el texto. Lo que una ejecución anterior cambió en el servidor puede mostrarlo también en una aplicación corregida, así que deshazlo antes |
| Not shown now (403) | No lo tiene. No se comparó con nada, así que mira la respuesta antes de darlo por corregido |
| Signed out | El servidor respondió como a alguien sin sesión iniciada |

**Retest** también puede terminar sin respuesta. Entonces indica el motivo, y el
último resultado se queda:

- una petición anterior a ese paso falla, o recibe otro estado que cuando
  añadiste el hallazgo;
- el servidor está caído u ocupado;
- falta el texto, y una petición anterior a ese paso ya no está en la secuencia.

No sale nada si la secuencia o el paso se borraron, o si el paso tiene ahora otro
método u otro host. Pulsa la línea del resultado para abrir la secuencia.

**Copy report** incluye las peticiones como pasos numerados, cada uno con su
estado y los nombres de los valores que un paso posterior toma de su respuesta.
También se oculta un valor cuyo nombre en la secuencia dice que inicia sesión,
como `token`.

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
`capture http list --since` acepta `30s`, `1h` o una hora con su zona, como
`2026-12-30T21:40:00+09:00`.

## Filtrar por Scope

En la UI, la pestaña **Scope** muestra una lista de inclusión y otra de
exclusión junto a los hosts y rutas capturados. **Add host to Scope**, en el
menú de una petición, añade su host a la lista de inclusión guardada, y solo
aparece para un host que no cubre ninguna de las dos listas. El botón **In
scope** sobre el historial HTTP filtra la tabla al Scope. Desde la CLI:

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
  guarda como `127.0.0.1`, y cubre todos sus puertos y rutas. El campo lo indica
  debajo, y `set-scope`, en `note`.
- Un nombre que no es ASCII se guarda como lo envía un navegador:
  `bücher.example.com` como `xn--bcher-kva.example.com`.
- Una línea puede llevar varios hosts, separados por comas o espacios.
- Se rechaza una línea que no nombra ningún host, y también una red como
  `192.0.2.0/24`. En ese caso no se guarda nada.

La API acepta la vista acotada como `in_scope_only`, pero `capture http list` no
tiene esa opción; filtra con `--host`.

<a id="changing-messages-with-replace-rules"></a>
## Cambiar mensajes con reglas Replace

**Capture ▸ Replace** contiene las reglas que cambian los mensajes de paso. Una
regla busca un texto o una regex en una parte de la petición o de la respuesta y
pone otro en su lugar. **Host and path** la limita a algunas direcciones, y
**Note and color** marca las filas que cambió. **Test** ejecuta la regla tal como
está en el editor, guardada o no, sobre la petición marcada en HTTP o, si no hay
ninguna, sobre la más reciente a la que se aplica, y muestra lo que cambia. No
envía nada ni añade ninguna fila.

<a id="where-a-rule-is-used"></a>
### Dónde se usa una regla

**Used in** tiene una casilla para cada uno de cuatro lugares. Una regla nueva
las tiene todas marcadas.

| Casilla | De quién son las peticiones |
| --- | --- |
| **Proxy** | Lo que envían por el proxy los navegadores, las aplicaciones y otros clientes |
| **Replay** | Replay, Send at once, Sequence y el agente |
| **Fuzzer** | El Fuzzer |
| **Checks** | Check access y las demás comprobaciones, Retest, Active Scan y Get scripts |

Una comprobación juzga lo que vuelve. Con **Checks** marcada, juzga una respuesta
que cambió tu regla: si un script convierte un 403 en un 200, Check access dice
que la otra cuenta recibe los datos. Por eso **Checks** se desmarca cuando una
regla pasa a ser un script. Márcala para una regla sin la que el servidor no
acepta ninguna petición, como una firma.

<a id="a-rule-as-a-script"></a>
### Una regla como script

Elige **Script** como **Target** para escribir la regla en JavaScript. Tiene una
de estas dos funciones, o ambas, y **Examples** ofrece cinco ejemplos para
empezar. Este firma cada petición:

```js
const key = "my-key";

function onRequest(request) {
  request.headers["X-Timestamp"] = String(Date.now());
  request.headers["X-Signature"] = hmacSha256(key, request.method + request.path + request.body);
}
```

Y este pasa el token de un inicio de sesión a las peticiones posteriores:

```js
let token = null;

function onResponse(response, request) {
  if (request.path === "/login") token = JSON.parse(response.body).access_token;
}

function onRequest(request) {
  if (token) request.headers["Authorization"] = "Bearer " + token;
}
```

| | Lo que tiene un script |
| --- | --- |
| `request` | `method`, `path` con su consulta, `headers`, `body` como texto y `bytes`, para leer y escribir. `scheme`, `host` y `port`, solo para leer: ninguna regla lleva una petición a otro servidor. En `onResponse` es la petición que se envió, solo para leer |
| `response` | `status`, `headers`, `body` y `bytes`, para leer y escribir. Un cuerpo comprimido se descomprime antes |
| `headers` | `headers["x-sign"]` sin distinguir mayúsculas de minúsculas, `null` si no existe. `delete headers["x-sign"]`, `headers.add(name, value)`, `headers.all(name)` y `for (const [name, value] of headers)` |
| `return reply({ status, headers, body })` | En `onRequest`: responde Sniper y no envía nada |
| `return drop()` | En `onRequest`: no se envía nada y el cliente recibe un 403 de Sniper, como con **Drop** en Intercept. En Replay, un error nombra la regla |
| `md5` `sha1` `sha256` `sha512` | `sha256(data)` en hexadecimal, o `sha256(data, "base64")` y `"bytes"` |
| `hmacSha1` `hmacSha256` `hmacSha512` | `hmacSha256(key, data)`, con el mismo tercer valor |
| `aesEncrypt` `aesDecrypt` | `aesEncrypt({ mode: "cbc", key, iv, data, as: "base64" })`, también con `ecb` y `gcm`. En GCM, la etiqueta va al final de los datos |
| `base64Encode` `base64UrlEncode` `hexEncode` | Y sus `…Decode`, que devuelven bytes: `toText(base64Decode(text))`. También están `atob` y `btoa` |
| `toBytes` `toText` `URLSearchParams` `uuid()` | Lo que indica su nombre |
| `console.log` | Aparece en **Test** y en las notas de la fila |

Los datos y las claves son un texto o bytes (`Uint8Array`). Las variables
declaradas fuera de las funciones conservan su valor de un mensaje al siguiente,
hasta que guardes otro código o cierres la sesión.

Cuando un script falla, el mensaje sigue como estaba, y la fila indica por qué y
en qué línea. Lo mismo vale cuando un script no llega a ejecutarse:

- Una llamada dispone de 1 segundo y 64 MB. Un mensaje que espera más de 5
  segundos a las llamadas anteriores sigue sin el script.
- Un cuerpo puede tener 16 MB, y una respuesta tiene que terminar: una sin
  longitud que no ha acabado a los 10 segundos sigue sin el script, igual que
  los server-sent events. WebSocket y gRPC quedan fuera.
- Una sesión puede tener 20 scripts activados, cada uno con 256 KB de código
  como máximo.
- No hay archivos, red, temporizadores ni imports.
- En el Fuzzer, las comprobaciones y Send at once, `reply` y `drop` son un error
  de esa petición, no una respuesta del servidor.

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
tal cual. **Import cURL**, que está en Replay cuando no hay pestañas y en el menú
de la petición, lee formularios `-F`. No lee archivos locales, así que cualquier
parte dada como `@file` o `<file` queda vacía.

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
sobrescritura. Sin ninguno de los dos va por HTTPS, sea cual sea el puerto, así
que pasa `--scheme http` para un servidor local por HTTP en claro.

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
sniper-cli replay at-once --tab-id <tab-id> --count 20 --look 118 --yes
sniper-cli replay at-once --group "checkout" --dry-run
```

Sniper retiene el final de cada petición hasta que todas las demás están listas
y entonces suelta los finales: por HTTP/2, los últimos frames en una sola
escritura sobre una conexión; por HTTP/1.1, el último byte de cada conexión. Un
servidor que admite menos peticiones HTTP/2 a la vez no recibe más que esas, y
el resultado lo indica. Las respuestas se cuentan por tipo, como
`18 × 200, 2 × 409`; pulsa un tipo para abrir una de sus filas en HTTP. Un final
que espera 10 segundos sale sin los demás.

Las respuestas no demuestran una condición de carrera: veinte 200 son correctos
en un «me gusta» que cuenta una sola vez. **Look at** es un GET que muestra lo
que hacen las peticiones, como el saldo, o una consulta GraphQL. Tiene que haberse
capturado con una cookie u otro inicio de sesión y una respuesta 2xx. Sale dos
veces antes que ellas y una vez dos segundos después, y el resultado dice lo que
muestra: `10 of 10 gave 200. balance: 100 → -500.` Lo que difiere entre las dos
primeras lecturas se omite, salvo un número:
`stock: 497 → 96, by itself -1 each time`. Si la página vino de una caché, el
resultado es **Unclear**. Sniper no da ningún veredicto, porque no sabe cuántas
veces es lo correcto. Si no eliges nada, se usa el GET más reciente de la misma
ruta, o de la ruta superior, de la cuenta que envía las peticiones. Con **None**
salen solas. Si falla la primera lectura, no sale ninguna. `--dry-run` lista lo
que puede servir de lectura.

### Enviar como otro usuario

Inicia sesión como el usuario B en un navegador con su propia sesión de Sniper,
haz clic derecho en una de esas peticiones en el historial HTTP y elige **Save
sign-in…**. La cookie y las cabeceras de inicio de sesión de esa petición
reciben un nombre, para el host al que fue. Para añadir otro host, guarda de
nuevo ese nombre desde una petición a ese host. Un nombre pertenece a la sesión
desde la que se guardó, y todas las sesiones pueden usarlo.

En Replay, haz clic derecho en la petición, en Pretty o Raw. **Sign in as**
lista los nombres guardados para su host, y **Signed out** quita la cookie y las
cabeceras de inicio de sesión. Una pestaña WebSocket los tiene en el menú junto
a **Connect**, para su handshake. Cuando aparezca `user B looks signed out`
sobre una respuesta, inicia sesión otra vez en el navegador de esa sesión y
pulsa **Update**. Sniper solo pone un inicio de sesión en peticiones a un host
para el que se guardó. Los valores están en la carpeta de la sesión y se borran
con ella.

Un inicio de sesión con un token que nombra su cuenta (un JWT) sigue por sí solo
al navegador de esa sesión: cuando el navegador recibe un token nuevo, lo lleva
la siguiente petición en la que Sniper pone ese inicio de sesión, también a
mitad de un ataque del Fuzzer o de una comprobación. Cualquier otro inicio de
sesión, y un valor que hayas reescrito tú, queda como está hasta que lo cambies.

Una comprobación de un GET o HEAD antiguo sale con el token más reciente de la
misma cuenta, y el diálogo nombra el inicio de sesión. El historial HTTP tiene
que tener la respuesta que dio el token antiguo. Lo mismo hace **Retest** cuando
el token del hallazgo ya caducó, si su control se autenticaba con ese mismo
token: el resultado dice entonces `with a newer token`. Todo lo demás sale tal
como se capturó: una petición que escribe o cierra la sesión, un token que se
estaba probando, un hallazgo sobre un token y una petición que lleva su token
también en la dirección. Si una comprobación termina con la sesión cerrada y el
historial HTTP tiene un inicio de sesión más reciente, pero Sniper no puede
saber si es de la misma cuenta, nombra la petición: mira de quién es y pulsa
**Update**.

Los tokens con un valor que es nuevo cada vez, como los de Entra ID y Keycloak,
no permiten saber que son de una misma cuenta. Una petición antigua con uno de
ellos sale tal como se capturó, y nada indica que haya uno más reciente: envíala
con el inicio de sesión guardado y comprueba después esa petición nueva.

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

<a id="checking-who-else-gets-the-same"></a>
### Comprobar quién más recibe lo mismo

**Check access** encuentra endpoints que entregan los datos de un usuario a otra
cuenta, o a alguien sin sesión iniciada. Recorre un servicio como un usuario,
haz clic derecho en una petición del historial HTTP y elige **Check ▸ Check
access…**, solo para ella o para todas las que se muestran. Los inicios de sesión
guardados para sus hosts y **Signed out** ya están marcados: desmarca aquellos
con los que no se deba pedir. El diálogo cuenta lo que sale al pulsar **Check**.

Envía GET, HEAD y consultas GraphQL a hosts dentro del Scope, para 2000
endpoints como máximo: de cada uno, la petición más reciente con un 2xx, dos
veces como su dueño y una por cada opción marcada. Deja fuera:

- las mutaciones de GraphQL, las rutas que cierran la sesión y las URL con una
  clave o un código de un solo uso;
- los archivos estáticos, los WebSocket, las peticiones sin inicio de sesión,
  los POST de GraphQL que solo llevan un hash de su consulta y lo que probó el
  propio Sniper sin recibir un 2xx.

**Scan ▸ Access** tiene una columna por cuenta:

| Veredicto | La respuesta |
| --- | --- |
| **Same** | Los datos del dueño: el mismo estado y ninguna diferencia que cuente |
| **Different** | Un 2xx con otros datos, como los que da `/me` |
| **Refused** | 401, 403, 404, 405, una página de inicio de sesión o un error de GraphQL sin datos |
| **Unclear** | Todo lo demás: ninguna respuesta, una cortada o una vacía |

Lo que difiere entre las dos respuestas del propio dueño no cuenta. Pulsa una
celda para ver las dos respuestas con los cambios marcados: `←` y `→` pasan a la
cuenta anterior o siguiente, y `↑` y `↓`, a la fila anterior o siguiente.

Una fila destaca cuando una cuenta recibe **Same**, salvo que los datos se
entreguen también sin sesión iniciada. Es solo una pista: puede que los datos
sean para todos los usuarios. Si sin sesión iniciada también sale **Same**, o
casi lo mismo, la página es pública. Si **Owner** no tiene nombre, mira de quién
son los datos: pueden ser de una cuenta que marcaste. Cuando el dueño parece
tener la sesión cerrada o no recibe un 2xx, no se prueba con nadie más. Las filas
que destacan van primero y, entre ellas, las de lo que una cuenta rara vez
recibe: un compañero recibe lo mismo en casi todas partes.

Una sesión conserva sus últimas 20 comprobaciones, o menos si suman más de 5000
endpoints. Las peticiones de esta comprobación, y las de todas las que se
explican más abajo, están en el historial HTTP.

Pulsa una línea en el resultado de una de las comprobaciones de más abajo, o de
**Send at once**, para abrir su petición. Junto a las pestañas de Capture
aparece entonces **Back to Check inputs**, o el nombre de la que fuera, que
vuelve a mostrar el resultado tal como estaba, hasta que empieza otra
comprobación o cambias de sesión.

Con `sniper-cli`, o pídeselo al
[agente](../../integrations/agent-panel.md#what-it-may-send) (en inglés):

```bash
sniper-cli access check --host app.example.com --as "user B" --signed-out --dry-run
sniper-cli access check --host app.example.com --as "user B" --signed-out --yes
sniper-cli access show --id <check-id>
```

**Through a cache** comprueba si una caché guarda la página del dueño donde
cualquiera puede leerla, como cuando la aplicación lee `/me;x.css` como `/me` y
el CDN guarda todo lo que termina en `.css`. La casilla solo aparece cuando una
respuesta capturada del host tiene una cabecera de caché, como `Age`, `X-Cache`
o `CF-Cache-Status`.

**Cuando una caché guarda la página del dueño, queda en ella una copia con un
nombre aleatorio, así que usa una cuenta de prueba.**

Por cada GET que no dio los datos sin sesión iniciada envía 17 peticiones como
máximo: como el dueño, a una forma de la dirección con un nombre aleatorio, como
`/me/<name>.css`, `/me;<name>.css` o `/me%0a<name>.css`, y después sin sesión
iniciada a la misma dirección. Si esa última también obtiene los datos,
**Cache** dice **Same** y la fila destaca:
`Anybody can read it at /me;<name>.css`. Si sin sesión iniciada se obtienen
también con un nombre nuevo, no hace falta ninguna caché, así que es
**Unclear**.

```bash
sniper-cli access check --host app.example.com --through-cache --dry-run
sniper-cli access check --host app.example.com --through-cache --yes
```

### Comprobar si un cambio tuvo efecto

Un 200 no demuestra que el usuario B cambiara un pedido del usuario A: hay
servidores que ignoran la escritura y responden 200, y otros que la hacen y
responden 404. **Check change…** lo comprueba con la cuenta del dueño. Está en
el menú junto a **Send** en Replay, para POST, PUT, PATCH y DELETE.

1. Escribe en la pestaña Replay los valores que quieres enviar.
2. **Send as**: un inicio de sesión guardado para el host, **Signed out**, **As
   written** para un campo que añadiste tú, o [**Another
   site**](#as-another-site).
3. **Look at**: un GET o una consulta GraphQL que muestra el objeto. Para una
   transferencia cuyo efecto se ve en `/me`, elige esa ruta. Si no está en la
   lista, abre antes su página en la aplicación.

**Send** hace dos lecturas como el dueño, envía la escritura, vuelve a leer y,
si nada cambió, lee otra vez dos segundos después. La escritura sale una sola
vez, también cuando no llega respuesta, y no sale si una lectura anterior falla
o parece hecha con la sesión cerrada. **El cambio permanece**: el resultado
indica el valor anterior, pero Sniper no lo restaura.

| Veredicto | Qué significa |
| --- | --- |
| **Changed** | El dueño recibe ahora otra cosa, como `status: "open" → "cancelled"`, o un 404 o 410, sea cual sea la respuesta a la escritura |
| **Unchanged** | La escritura recibió un 2xx, y el dueño recibe lo mismo |
| **Refused** | La escritura recibió 401, 403, 404, 405, una página de inicio de sesión o un error de GraphQL, y el dueño recibe lo mismo |
| **Unclear** | El resultado indica el motivo: la escritura recibió un 202, 302 o 500, falló la última lectura, o todos los valores enviados ya estaban ahí |

Lo que cambia por sí solo, como un contador de visitas, no se cuenta, y si un
número así avanzó después mucho más, el resultado es **Unclear**. Un valor que
sirve para iniciar sesión no se muestra. **Add finding…** empieza un hallazgo
con el cambio.

**Also send** añade un campo que no tiene ningún formulario de la aplicación,
porque algunos servidores guardan todo lo que reciben. Lista los campos que la
lectura muestra y la escritura no lleva, como `role` o `price`. Escribe otro
valor para uno y saldrá en el cuerpo de la escritura. Una lista solo entra en un
formulario que ya tiene una, como `tags[]` o como `tags` dos veces. **Look at**
pasa a una página de la cuenta que envía la escritura, y el veredicto trata solo
de los campos añadidos:

- **Changed**: la lectura tiene justo el valor que escribiste en lugar de otro:
  `role: "member" → "admin"`.
- **Unchanged**: el campo tiene el valor que tenía, y la lectura muestra otro
  valor nuevo de la escritura, o es la página del mismo objeto que cambia el PUT
  o PATCH, leída con la cuenta que envía la escritura.
- **Unclear**: la lectura no muestra el campo, o no muestra nada más de la
  escritura; el servidor lo convirtió en otro valor; o tu valor ya estaba ahí
  antes, o solo lo tiene algo nuevo.

**Leave out** envía la escritura sin una de las cosas que lleva, para ver si el
servidor la exige: un token anti-CSRF, `approved_by`, `price`. Lista los campos
del cuerpo, los valores de la query, las cabeceras de la aplicación y las
cookies, por su nombre, o como `part 2 of the body` si el nombre puede ser un
secreto. **Changed** significa entonces que la escritura tiene efecto sin ella.
**Sin lo que nombra el objeto, como un `id`, una escritura puede cambiar más que
ese objeto**, así que elige con cuidado. Una escritura sale con un campo añadido
o sin una de sus cosas, no con ambos cambios.

```bash
sniper-cli access change --tab-id <tab-id> --as "user B" --dry-run
sniper-cli access change --tab-id <tab-id> --look 118 --as "user B" --yes
sniper-cli access change --tab-id <tab-id> --look 118 --also role=admin --yes
sniper-cli access change --tab-id <tab-id> --look 118 --leave-out approved_by --yes
```

`--dry-run` lista las peticiones que sirven de lectura, y sin `--look` se usa la
primera. El agente también puede hacerlo.

<a id="as-another-site"></a>
#### Como otro sitio

**Another site**, en **Send as**, muestra qué ocurre cuando una página de un
sitio cualquiera hace que el navegador de la persona envíe la escritura (CSRF).
Está disponible para un POST autenticado con una cookie.

**La escritura sale una vez, y lo que cambia permanece.** Lleva las cookies que
un navegador envía desde allí, el `Origin` de otro sitio, o `null` si es un
formulario, y ningún `Referer`. La query y el cuerpo salen como los escribiste,
incluido un token anti-CSRF si lo hay. El JSON sale como `text/plain`, y las
cabeceras propias de la aplicación no se envían. **Un servidor que solo lee JSON
ve entonces un cuerpo vacío, y puede tomar el borrado de uno por el borrado de
todos.**

No sale nada en estos casos:

- un PUT, PATCH o DELETE, o un cuerpo que no es un formulario, texto plano ni
  JSON, porque un navegador pregunta antes al servidor;
- una escritura cuya cookie de inicio de sesión consta en el historial HTTP con
  `SameSite=Lax` o `Strict`;
- una escritura con una cabecera que una página así no puede enviar y sin la
  cual el servidor puede hacer más, como `Idempotency-Key`, `If-Match` o una que
  sustituye el método.

No hay veredicto, y ningún hallazgo se crea por sí solo. El resultado dice:

- qué respondió el servidor a la escritura:
  `The write answers 302 to /account.`;
- qué cambió: `email: ada@example.com → eve@example.com`, o
  `Nothing changed in /account.` Un cambio que lleva `The page showed it once` ya
  no estaba dos segundos después;
- qué tiene que saber una página así, o qué no puede enviar:
  `"_token" went out with its value and was not tried without it. It went without x-team.`

Un valor nuevo que puede ser un secreto, como un código de recuperación, aparece
como `(hidden)`. Abre la última lectura para verlo.

Si algo cambió y una página así no tiene que saber nada secreto, cualquier sitio
puede hacer el cambio: **Add finding…** empieza un hallazgo, y tú eliges su
severidad. Para ver si el servidor exige un token que salió con la escritura,
elige **Leave out…** debajo del resultado y después **Send**: la misma escritura
sale una vez más, sin él. Si la primera cambió algo, escribe antes otros valores
en la pestaña, porque la lectura no puede mostrar dos veces el mismo cambio.

```bash
sniper-cli access change --tab-id <tab-id> --as-another-site --dry-run
sniper-cli access change --tab-id <tab-id> --as-another-site --yes
sniper-cli access change --tab-id <tab-id> --as-another-site --leave-out _token --yes
```

Sin `--look` usa un GET capturado de lo que cambia la petición. Si el historial
HTTP no tiene ninguno, no sale nada: abre antes esa página en el navegador, o
indica otro GET.

<a id="trying-ways-around-a-403"></a>
### Probar formas de evitar un 403

Un 403 viene a menudo de un proxy situado delante de la aplicación, y los dos
pueden leer una misma dirección de forma distinta. **Try ways around** indica si
la aplicación responde a lo que el proxy debía rechazar. Haz clic derecho en un
GET o HEAD que recibió 401 o 403, en el historial HTTP o en **Scan ▸ Access**, y
elige **Check ▸ Try ways around…**. El host tiene que estar en Scope.

**Try** envía la petición rechazada y hasta 24 formas de escribirla, una tras
otra y con el mismo inicio de sesión, 52 peticiones como máximo:

- La ruta: `/`, `;`, `.json` o `%20` al final; `//`, `/./` o `/x/..;/` en lugar
  de una barra; una letra como `%61`; mayúsculas; `v1` en lugar de una versión
  posterior, y otras parecidas.
- `X-Original-URL` y `X-Rewrite-URL` con la ruta, y una petición a `/`.
- Las cabeceras que indican la dirección del cliente, como `X-Forwarded-For`,
  con `127.0.0.1`.

El método, el host y `Host` no cambian. Un 2xx solo cuenta si, con la misma
forma, una ruta que no existe recibe otra cosa.

| Resultado | Qué significa |
| --- | --- |
| **Same as #118** | La respuesta es la que recibió otro inicio de sesión en #118 |
| En la lista sin esa marca | La petición pasó. Mira qué muestra y pulsa **Add finding…** |
| `3 answer so for any path` | Una ruta que no existe recibe lo mismo |
| `2 unclear` | Un 5xx, ninguna respuesta, una vacía, una página distinta cada vez o un rechazo con estado 200. `sniper-cli` las nombra |

Cuando alguna forma pasa, la petición rechazada sale hasta ocho veces más. Si
también pasa, el rechazo desapareció por sí solo y no hay resultado. Un 429
termina la comprobación, igual que tres formas seguidas sin respuesta.

Con `sniper-cli`, o pídeselo al agente:

```bash
sniper-cli access around --request 12 --dry-run
sniper-cli access around --request 12 --yes
```

<a id="trying-a-request-as-another-site"></a>
### Probar una petición como otro sitio

Una página de cualquier sitio puede hacer que un navegador envíe una petición
con las cookies de la persona. **Try as another site** indica si una página así
puede además leer la respuesta (CORS), o abrir un WebSocket. Haz clic derecho en
un GET con sesión iniciada que recibió un 2xx, o en un WebSocket con estado 101,
en el historial HTTP y elige **Check ▸ Try as another site…**. También está en
el menú **⋯** de un hallazgo de CORS. El host tiene que estar en Scope. Para un
POST, PUT, PATCH o DELETE, consulta [más abajo](#a-write-as-another-site).

**Try** envía 15 peticiones como máximo: la petición tal cual, la misma sin
sesión iniciada, y la misma sin las cabeceras que añade la aplicación, como la
enviaría una página de uno de estos sitios:

- cualquier otro sitio, y un iframe con `sandbox` (`null`);
- uno que se parece al sitio: `https://app.example.com.<random>.example.net`,
  `https://<random>example.com` o `https://appxexample.com`;
- otro subdominio, y el propio sitio por http.

Una respuesta que es un script, como JSONP o `var user = {…}`, se pide también
como script, porque cualquier página puede ejecutarlo. De un WebSocket solo sale
el handshake, y ningún frame; Sniper escucha durante un segundo.

Hay un hallazgo cuando una página así obtiene los datos propios de la persona y
sin sesión iniciada no se obtienen:

- **High** para cualquier otro sitio, también para uno que solo se parece al
  sitio.
- **Medium** cuando el historial HTTP no tiene ningún `Set-Cookie` de una cookie
  que la respuesta necesita: entonces no se sabe si un navegador la envía.
- **Low** para un subdominio o una página por http, o cuando sin sesión iniciada
  solo difiere un valor true o false.

Qué no indica:

- Una cookie con `SameSite=Lax` o `Strict`, sin `SameSite`, o con `Partitioned`,
  se queda fuera, como en Chrome. Si la respuesta la necesita, como mucho se
  encuentra un subdominio.
- Un WebSocket que hace lo mismo sin sesión iniciada no es concluyente: es
  público, o se autentica más tarde. Tampoco lo es uno que dice otra cosa, o
  menos, al otro sitio.
- Un script que empieza de otra manera, como `var isLoggedIn = true;`, no se
  prueba: si su cookie va con la petición, el resultado no es concluyente.
- Una petición que se autentica solo con una cabecera no se envía. Un navegador
  no añade ninguna por sí solo, salvo `Basic`, `Digest`, `NTLM` y `Negotiate`,
  que esta comprobación no prueba.

Un 429 o 503 termina la comprobación. **Retest** sirve para este hallazgo.

Con `sniper-cli`, o pídeselo al agente:

```bash
sniper-cli access other-site --request 12 --dry-run
sniper-cli access other-site --request 12 --yes
```

<a id="a-write-as-another-site"></a>
#### Una escritura como otro sitio

Un POST, PUT, PATCH o DELETE puede cambiar datos, así que sale **una vez como
máximo**. Antes, Sniper pregunta al servidor por OPTIONS, como hace un
navegador, para cada uno de los orígenes anteriores. Eso no cambia nada. La
escritura sale desde el primero que el servidor deja pasar.

- Si el servidor no deja pasar ninguno, un navegador no envía la escritura, y
  Sniper tampoco. Solo un POST con un formulario o texto plano y sin ninguna
  cabecera de la aplicación no necesita la pregunta, y sale en cualquier caso.
- Una página también puede enviar así cualquier otro POST: como texto plano y
  sin las cabeceras de la aplicación. No se probó si el servidor lo acepta, así
  que el resultado no es concluyente.
- La escritura conserva todo lo que lleva, porque sin lo que nombra el objeto
  podría cambiar más que ese objeto. Una cookie que un navegador retiene no se
  envía, y el diálogo la nombra antes de empezar, igual que `goes` con
  `--dry-run`.
- Hay un hallazgo cuando la respuesta a la escritura también permite ese origen,
  es la misma que recibiste tú, salvo una hora o un valor aleatorio, y el
  historial HTTP muestra la misma escritura rechazada sin sesión iniciada:
  **Medium**, o **Low** para un subdominio, una página por http o una respuesta
  que solo contiene un valor true o false. No hay **Retest**, porque la enviaría
  una vez más.
- La comprobación no envía la escritura sin sesión iniciada. Si el historial
  HTTP no tiene ese rechazo, el resultado no es concluyente, porque puede que
  cualquiera reciba esa respuesta. Si tiene la misma respuesta sin sesión
  iniciada, no sale nada.
- Un token en la dirección, el cuerpo o una cabecera, como `X-CSRF-Token`,
  también se envía. Entonces el resultado no es concluyente y nombra el token,
  porque una página así tiene que saberlo.

**Leave the POST out** solo pregunta por OPTIONS. Un origen que el servidor deja
pasar es entonces una pista, y no un hallazgo. El resultado trata de la
respuesta. Si la escritura tuvo efecto lo indica [Check
change](#as-another-site).

```bash
sniper-cli access other-site --request 21 --ask-only --yes
```

<a id="checking-the-token-of-a-request"></a>
### Comprobar el token de una petición

**Check token** indica si un servidor acepta un JWT que nadie firmó. Haz clic
derecho en un GET o HEAD que recibió un 2xx y se autentica con un JWT, en una
cabecera o una cookie, y elige **Check ▸ Check token…**. En Replay está en el
menú junto a **Send**. El host tiene que estar en Scope. El diálogo indica
cuántas peticiones salen como máximo.

**Check** envía la petición sin cambios, luego sin lo demás que pueda
autenticarla, y luego sin el token. Después la envía con tokens falsificados, y
otra vez con el firmado:

| Token | Hallazgo |
| --- | --- |
| Un bit de la firma cambiado | JWT accepted with a broken signature (Medium) |
| Sin firma; `alg` `none`, `None`, `NONE` o `nOnE` | JWT accepted without a signature (High) |
| RS, PS o ES firmado como HS256 con la clave pública | JWT accepted with the public key as its secret (High) |
| Un claim más, con la firma anterior | Ninguno |

Hay un hallazgo cuando un token falsificado recibe lo mismo que el firmado, dos
veces, y la petición sin token no. Si se acepta una firma rota, los tokens de
las dos filas siguientes no se prueban. Antes de informar de una firma rota,
mira si la respuesta tiene algo de la persona: una página que es igual para todo
el que tiene un token da el mismo resultado.

La clave pública sale del historial HTTP: un JWKS, un certificado o un PEM del
sitio o del emisor. Si el resultado dice que la clave no se probó, abre la
dirección que la tiene, como el JWKS del emisor, y comprueba otra vez.

Una comprobación es de una sola petición, y otra carpeta del host puede tener
otro verificador. Debajo del resultado se indica dónde más tiene el historial
HTTP un token de la misma cuenta, en tres sitios como máximo:
`The same token also signs in /api/v1 (12 requests). Not checked there.` Pulsa
esa línea para abrir una de estas peticiones.

Qué no hace:

- No envía ningún token a nombre de otra persona: una aplicación que no lee la
  firma puede crear o cambiar esa cuenta.
- Otra cookie o cabecera que también pueda autenticar la petición, con un valor
  de ocho caracteres o más, nunca sale junto con un token falsificado. Si la
  respuesta la necesita, el resultado no es concluyente.
- Si hay varios tokens, prueba tres como máximo y nombra los demás detrás de
  `Not tried`.
- No empieza si el token caducó y otro valor de la petición puede renovarlo, si
  el token comparte su cookie con algo que puede renovarlo, o si está también en
  la dirección.

El resultado tampoco es concluyente cuando solo se acepta el token con un claim
más, o cuando el firmado se rechaza al final. Un 429 o 503 termina la
comprobación.

Si el token está firmado con un secreto conocido, como un ejemplo publicado, el
resultado también lo dice. Un hallazgo nombra la cabecera o la cookie y los
claims, y nunca lleva el token. **Retest** distingue una corrección de un token
caducado.

Con `sniper-cli`, o pídeselo al agente:

```bash
sniper-cli access token --request 12 --dry-run
sniper-cli access token --request 12 --yes
```

<a id="checking-the-values-of-a-request"></a>
### Comprobar los valores de una petición

**Check inputs** indica qué valores de una petición trata el servidor como algo
más que texto: en una consulta, una plantilla, una ruta o una dirección. Haz
clic derecho en una petición del historial HTTP y elige **Check ▸ Check
inputs…**. El host tiene que estar en Scope. El diálogo nombra los valores e
indica cuántas peticiones salen.

Antes de pulsar **Check**:

- **Puede cambiar datos.** Cada petición de un POST, PUT, PATCH o DELETE puede
  hacerlo. Lo que haya creado se queda en el servidor, y el resultado dice
  cuántas respuestas fueron 201.
- **Puede bloquear una cuenta.** Una contraseña, un PIN o un código de la
  petición sale tal como se capturó, una y otra vez, y puede que ya no sea
  correcto.
- En un inicio de sesión, cada petición con otro valor es un intento fallido. Un
  servidor que los cuenta para tu dirección IP puede bloquearla, incluso con la
  contraseña correcta.

Con una contraseña, un PIN o un código, no sale nada si la respuesta capturada
es un 4xx o falta, y la comprobación termina si la primera respuesta no es la
capturada.

Los valores son los de la query, los de un formulario, los de JSON y los de XML,
y los ID de la ruta: 10 en total como máximo. Los de XML se nombran por su lugar
en el documento: `order/item` es un texto y `order/@id`, un atributo, y en SOAP
ese camino empieza en el cuerpo. Un valor detrás de un `<key>`, como en un
plist, lleva ahí su posición, `dict/string[2]`, porque la clave puede ser un
secreto. Las cookies y las cabeceras no se prueban. Tampoco estos, que el
diálogo nombra, como en `Not tried: pin`:

- contraseñas, PIN, códigos de un solo uso, claves de API y tokens, por su
  nombre;
- en un inicio de sesión, todo menos el nombre del usuario;
- `arg0`, `arg1` y similares de una operación en XML como `signOn` o
  `checkPassword`. Para otra operación, el diálogo dice que nada los nombra,
  porque uno puede ser una contraseña;
- en una petición que puede cambiar datos, un número de cuatro a ocho dígitos,
  salvo que su nombre diga que cuenta algo;
- los números en JSON, y todos los valores en formularios multipart;
- una cabecera de SOAP, y un cuerpo XML con un DTD propio, en una codificación
  distinta de UTF-8 o con un error.

La petición sin cambios sale tres veces, o seis si la página cambia por sí sola,
y hasta siete veces más después de una reacción. Por cada valor salen como
máximo 18 peticiones con ese valor cambiado, o 22 en un inicio de sesión con
contraseña, y más si se prueba como una ruta (16), una redirección (11), una
cabecera (3) o una dirección de tu servidor OAST (2, una más para toda la
comprobación, y cuatro más si el servidor la llamó). Con un cuerpo XML salen hasta
11 más, y otras 3 a 7 si OAST está activado. Una petición que puede cambiar
datos, nombra a un usuario o lleva una contraseña, un código o una clave sale
además una vez sin cambios después de cada dos de esas peticiones.

| Qué sale | Qué detecta |
| --- | --- |
| `'` y `''`, `"` y `""`, `\` y `\\` | Medium: el valor está entre comillas en una consulta o un script |
| `/0` y `/1` detrás de un número | High: el servidor lo calcula, como hace una consulta sin comillas |
| `/*x*/` y `/x*/` detrás de cualquier otro valor | High: el servidor se salta un comentario, como en `ORDER BY` |
| `x/../1002` en lugar de un ID | Medium: el valor se pone en la dirección de otra petición |
| Un cálculo en `{{ }}`, `${ }`, `#{ }` y `<%= %>` | High: un motor de plantillas lo resuelve |
| `{"$eq":"bob"}` o `name[$eq]=bob` para el usuario, en un inicio de sesión con contraseña | High: una base de datos como MongoDB lee un operador, así que `$ne` inicia sesión sin el nombre |
| `<`, `"`, `'` y `</script` | Medium: vuelven en la página sin escapar. No se prueba en XML |
| `/etc/passwd`, `win.ini` o `/proc/version` en lugar de una ruta | High: el servidor abre archivos fuera de la carpeta prevista |
| Una dirección en `example.com` en lugar de una a la que lleva la respuesta | Low, o Medium en un inicio de sesión: una redirección a cualquier sitio que nombre el valor |
| Un salto de línea y una cabecera detrás | Medium: la cabecera vuelve como una más de la respuesta |
| Una dirección de tu servidor OAST | High: el servidor la abre. Low: solo resuelve el host |
| Un `DOCTYPE` en un cuerpo XML, con una entidad de `/etc/passwd` o `win.ini`, o de una dirección de tu servidor OAST | High: el parser abre entidades externas (XXE). Low: solo resuelve el host |

Lo de las cinco últimas filas solo sale donde encaja:

- **Una ruta**: el valor parece una, como `invoice.pdf`, o tiene un nombre como
  `file`. Si la petición puede cambiar ese archivo, recibe `/proc/version`, que
  nada puede cambiar.
- **Una redirección** o **una cabecera**: la respuesta capturada envía al
  navegador a la dirección del valor, o tiene el valor en una cabecera. Sniper
  no abre la dirección.
- **OAST** está activado, y el valor es una dirección o tiene un nombre como
  `webhook`. La comprobación espera callbacks durante 10 segundos. Si llega uno,
  prueba esa dirección dos veces más, 10 segundos cada una, junto a otra que
  nada debería llamar: un filtro puede llamar a todo lo que ve cuando le llega
  el turno. Los callbacks que llegan más tarde están en **Capture ▸ OAST**.
- **Un `DOCTYPE`**: el cuerpo es XML. Primero sale una entidad con una palabra
  inventada, en lugar de un valor cada vez, cinco como máximo. El archivo solo
  se pide donde vuelve esa palabra. El hallazgo necesita el texto del archivo, o
  una llamada. Una dirección en una entidad que el cuerpo no usa delata a un
  filtro que llama a todas. Que el servidor ponga la palabra no es un fallo, y
  el resultado lo dice.

`$eq` no sale en ninguna otra petición: una aplicación que espera un texto puede
ignorar el filtro entero, y entonces una petición que cierra una cuenta las
cierra todas. Para probarlo, escribe `name[$eq]=bob` en Replay.

Un valor que reacciona igual cada vez está en **Findings**, y su línea en el
diálogo lo abre. Otros resultados:

| Resultado | Qué significa |
| --- | --- |
| `Nothing reacted` | El valor aún puede ser inseguro: una aplicación puede responder a una consulta fallida igual que a una sin resultados |
| `2 values unclear` | No se anota nada, por ejemplo porque la página cambia demasiado por sí sola o porque un firewall responde en lugar de la aplicación |
| `Each request got 401`, o `the request as it is gets another answer now` | La sesión terminó, el enlace ya se usó o el servidor bloquea la comprobación. Captura la petición otra vez |
| `The server refuses a DOCTYPE` | Ninguna entidad entra. Puede que lo rechace un firewall situado delante |
| `file is read as a path` | El servidor lo lee como una ruta, pero no dio ningún archivo de fuera de su carpeta. No se anota nada |

Un 429 o 503 termina la comprobación, igual que tres peticiones seguidas sin
respuesta. Después de **Stop**, en **Findings** solo quedan los archivos, las
redirecciones y las cabeceras que ya se habían encontrado.

**Retest** funciona si las dos respuestas tenían estados distintos, y con una
plantilla, un archivo, una redirección y una cabecera. Para los demás, elige
**Check inputs…** otra vez. De un POST solo sale la petición con el fallo, una
vez, así que **Gone** puede ser una sesión terminada cuya respuesta se parece a
la capturada, y **Still there**, un servidor que falla siempre con la misma
respuesta.

Con `sniper-cli`, `--yes` también confirma que una contraseña puede volver a
salir, y una petición que puede cambiar datos necesita `--can-change`. El agente
solo puede comprobar un GET o HEAD.

```bash
sniper-cli findings check-inputs --request 12 --dry-run
sniper-cli findings check-inputs --request 12 --yes
sniper-cli findings check-inputs --request 14 --can-change --yes
```

<a id="guessing-parameters"></a>
### Adivinar parámetros

**Guess parameters** busca nombres que un endpoint acepta y que no muestra
ninguna página, script ni respuesta, como `debug` o `include_deleted`. Haz clic
derecho en un GET o HEAD del historial HTTP, elige **Check ▸ Guess parameters…**
y después **Query** o **Headers**. El host tiene que estar en Scope. El diálogo
indica cuántos nombres y cuántas peticiones salen.

- **Query** tiene los nombres del sitio que ya conoce esta sesión, y después
  unos 1450 que las aplicaciones suelen tener. 32 nombres que activan algo, como
  `debug` e `is_admin`, salen también con `1` y `true`.
- **Headers** tiene unos 100 que leen servidores y frameworks, como
  `X-Forwarded-Host`. Ninguna caché guarda las respuestas para otros.
- Un valor de la query que es una lista de campos, como `expand=tags,uploader`,
  sale también con hasta 30 campos más de la respuesta JSON capturada. El
  diálogo indica en cuál.
- Quedan fuera los nombres que sirven para iniciar sesión y los que indican qué
  hacer, como `delete`.

Cada petición lleva muchos nombres, cada uno con un valor aleatorio como
`7-k3f0a9c41b7d2e85`. Una aplicación puede guardar para tu cuenta el valor de un
nombre como `lang` o `per_page`. Una contraseña, un PIN o un código de la
petición sale cada vez y puede bloquear la cuenta, como en [Check
inputs](#checking-the-values-of-a-request).

Un nombre cuenta cuando hace lo mismo cinco veces y uno inventado, en una
petición aparte, no hace nada. Su línea abre la petición en el historial HTTP, y
**Check inputs**, junto a un nombre de la query, sigue con esa petición. En un
terminal: `sniper-cli findings check-inputs --request` con el `number` del
nombre. El resultado puede ser:

- `include_deleted changes the answer`, o `debug=1 changes the answer`.
- `lang comes back in the page`: su valor aparece en la página, así que mira
  cómo está escapado.
- `expand also takes owner: password_hash, totp_secret and 4 more fields`: la
  respuesta tiene estos campos cuando la lista incluye también `owner`. Los
  valores están en la petición que abre la línea.
- `X-Forwarded-Prefix comes back in the page, and the cache gives that page to
  others`: si las respuestas muestran una caché, la cabecera sale una vez más a
  una dirección con un nombre aleatorio. Después se pide esa dirección sin
  sesión y sin la cabecera, y la caché aun así respondió con el valor.

**Findings** tiene un hallazgo Info con todos los nombres de la query y otro con
los de las cabeceras. Una página que una caché da a otros es un hallazgo Medium
aparte. Una ejecución posterior que no se haya detenido reemplaza los de su tipo.

Qué no indica:

- Los nombres que solo hacen algo juntos no se indican. El resultado dice cuándo
  puede haberlos.
- Si la página cambia por sí sola, no se tienen en cuenta ni esa parte ni ningún
  número. Si se mantiene igual menos de la mitad, solo se compara el estado.
- Si un servidor rechaza todo nombre que no conoce, no se puede encontrar nada.
- En una lista solo cuentan los campos nuevos que salen debajo del propio campo,
  o en una lista de los objetos cuyos ID tiene. Una aplicación puede ponerlos en
  otro sitio.
- Si las respuestas muestran una caché, Sniper comprueba primero si distingue
  los nombres de la dirección. Si no los distingue, la ejecución termina. Una
  caché que guarda una página solo tras muchas peticiones, o varias que
  responden por turnos, aún pueden dar a otros la respuesta a un intento.

Un 429 o 503 termina la ejecución, igual que tres peticiones seguidas sin
respuesta, o una página distinta de la de antes, como la de un firewall.

Con `sniper-cli`, o pídeselo al agente:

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
Cuando se usan, los inicios de sesión guardados están en `sign-ins.json`, la
conversación del panel Agent en `agent.json` y las conexiones del relé en
`tcp-history/`. Sniper lee los cuerpos desde `transactions.ndjson` por
desplazamiento en bytes, así que no edites estos archivos mientras Sniper esté
en ejecución.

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
`runtime-state.json` dentro del directorio de datos: `$SNIPER_DATA_DIR` si está
definida y, si no, el directorio por defecto, cuya instancia puede no ser la que
iniciaste. Pasa `--api` cuando haya más de una instancia en marcha.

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
