# Arquitectura de Sniper

[English](../architecture.md) · [한국어](../ko/architecture.md) · [日本語](../ja/architecture.md) · [简体中文](../zh-cn/architecture.md) · **Español**

## Diseño

Sniper es un proxy de tráfico local construido en torno a la captura directa:

- el tráfico entra por un listener de proxy dedicado
- las transacciones capturadas se normalizan en un único almacén en memoria
- un listener independiente de UI/API sirve los registros y paneles de detalle
- una autoridad certificadora local establece confianza mediante un host
  dedicado `sniper`
- un registro de sesiones aísla tráfico, reglas y ajustes de ejecución por
  espacio de trabajo
- las nuevas funciones deben acoplarse al modelo de transacción compartido en
  etapas explícitas (aceptar, normalizar, interceptar, reenviar, posprocesar,
  persistir/publicar), no dentro de la lógica de sockets

Rust aporta baja sobrecarga de memoria y buena concurrencia para E/S de proxy,
un solo binario desplegable y límites de tipos estrictos entre captura,
almacenamiento y UI/API. El núcleo puede escalar a flujos de alto volumen sin
reescribirse.

| Capa | Tecnología |
|---|---|
| Núcleo | Rust: proxy, MITM, TLS y gestión de sesiones |
| HTTP | `hyper` + runtime asíncrono `tokio` |
| TLS | `rustls` + `rcgen` para generar certificados al vuelo |
| Servidor de UI | `axum` sirviendo la SPA incrustada |
| Frontend | JS y CSS puros, sin framework y sin paso de compilación |
| Ventana de escritorio | WebView nativo (`wry`) |

## Estructura del sistema

```mermaid
flowchart LR
    Client["Navegador / CLI / App móvil"] --> Proxy["Listener de proxy (:8080)"]
    Proxy --> Capture["Normalizador de transacciones"]
    Capture --> Store["Almacenes de sesión activa"]
    SessionRegistry["Registro de sesiones + instantáneas en disco"] --> Store
    Store --> API["Listener de UI/API (:23001)"]
    API --> UI["UI de escritorio + espacio de sesión"]
    Proxy -. bootstrap .-> SpecialHost["sniper / portal de certificados"]
    SpecialHost --> CA["CA raíz persistente"]
```

En modo escritorio el mismo núcleo corre en un único proceso detrás de una
ventana nativa. Un WebView incrustado habla con un listener local de UI/API en
un puerto automático, y ese listener comparte el búfer circular en memoria y el
bus de eventos con el proxy. La ventana usa WebKit en macOS y WebView2 en
Windows. El perfil de WebView2 vive dentro del directorio de datos, para que una
instalación en una carpeta de aplicación de solo lectura siga funcionando.

## Módulos

- `src/proxy.rs`: acepta tráfico de proxy HTTP, reenvía HTTP en claro al origen,
  termina `CONNECT` para MITM HTTPS y termina `CONNECT sniper:443` en local para
  servir el portal de certificados.
- `src/certificate.rs`, `src/special_host.rs`: la CA raíz persistente y el
  portal `http://sniper` / `https://sniper` que la entrega en PEM y DER.
- `src/store.rs`: un búfer circular acotado de transacciones que emite eventos
  en vivo hacia la UI.
- `src/session.rs`: metadatos de sesión y espacio de trabajo activo; persiste
  ajustes, registros, WebSockets, reglas y registros de Fuzzer de cada sesión en
  `data_dir/sessions/<session-id>`.
- `src/session_ports.rs`: un puerto de proxy en loopback que registra en una
  sesión concreta, sea cual sea la sesión activa, para que varias sesiones
  capturen a la vez. Cada puerto abierto retiene el único contexto escribible de
  su sesión y sus peticiones lo usan directamente. Cada número se asigna una vez
  desde 18081 en adelante y se guarda en `session-ports.json` hasta que se
  elimina la sesión. Este módulo mantiene también la única lista de listeners
  propios de Sniper que consultan todas las protecciones contra conexiones de
  vuelta hacia Sniper. El diseño está en
  [el diseño de puertos de sesión](../superpowers/specs/2026-11-19-session-proxy-ports-design.md).
- `src/model.rs`: esquema de transacción compartido por el proxy, la API y el
  resto de herramientas.
- `src/unread.rs`: qué hosts debía leer una sesión por HTTPS y no pudo, y por
  qué. El almacén lo mantiene al día a medida que llegan filas.
- `src/graphql.rs`: las operaciones de una petición GraphQL, por nombre y tipo.
  El almacén las lee una vez, al registrar la petición; HTTP, el mapa, Check
  access y Not called usan lo que guardó.
- `src/scanner.rs`: escáner pasivo de vulnerabilidades.
- `src/intercept.rs`, `src/match_replace.rs`: cola de interceptación de
  peticiones y reglas Replace.
- `src/fuzzer.rs`, `src/websocket.rs`: motor de fuzzing por payloads y captura
  de WebSocket. `src/fuzzer/odd.rs` encuentra los resultados que respondieron
  distinto a los demás.
- `src/import.rs`, `src/import/`: archivos que una persona importa en una
  sesión. Las peticiones de un archivo HAR o de Save items de Burp entran en el
  almacén como capturadas, y los endpoints de una definición de API o de un
  esquema GraphQL, en la lista de los que nadie llamó.
- `src/access.rs`, `src/access/`, `web/access.js`: Check access. `plan.rs` elige
  una petición por endpoint, `access.rs` la envía como cada cuenta y
  `verdict.rs` juzga las respuestas con `response_changes.rs`. `cache.rs`
  pregunta como el dueño en una dirección aleatoria que una caché puede guardar,
  y después sin sesión iniciada en esa misma y en otra que el dueño nunca pidió.
- `src/access/change.rs`, `web/check-change.js`: Check change de Replay. Dos
  lecturas como el dueño, una escritura como otra cuenta y otra lectura: lo que
  recibe el dueño, y no lo que respondió la escritura, indica si tuvo efecto.
  Con `src/access/change/also.rs` la escritura lleva además campos que la
  lectura muestra y a ella le faltan, como un rol, y el veredicto trata de esos.
  Con `src/access/change/forged.rs` sale como una página de otro sitio puede
  hacer que la envíe un navegador. Entonces no hay veredicto: indica qué
  respuesta recibió la escritura, qué cambió y qué tiene que saber una página
  así.
- `src/access/around.rs`, `web/around.js`: Try ways around. Un GET rechazado
  sale con su ruta escrita de otras formas, y también una ruta que no existe:
  la forma solo cuenta como vía de paso si las dos reciben respuestas distintas.
- `src/access/other_site.rs`, `web/other-site.js`: Try as another site. Una
  petición con sesión iniciada sale como la enviaría la página de otro sitio. El
  origen que permite la respuesta, el `Set-Cookie` de la cookie y la respuesta
  sin sesión iniciada indican juntos si una página así obtiene los datos. Antes
  de una escritura, `src/access/other_site/writes.rs` pregunta por OPTIONS, y la
  envía una vez como máximo.
- `src/access/token.rs`, `web/check-token.js`: Check token. Un GET autenticado
  con un JWT sale con tokens que nadie firmó. Uno aceptado solo cuenta si la
  respuesta no se da sin el token, y si el servidor rechaza uno roto o la falta
  de token.
- `src/access/inputs.rs`, `web/inputs.js`: Check inputs. Cada valor de una
  petición sale con un signo y con dos. Solo lo que lee el signo como algo más
  que texto responde al primero de otra forma que al segundo. Una contraseña o
  un código que lleve sale tal como se capturó, después de un sí, y la
  comprobación termina si la petición sin cambios recibe una respuesta distinta
  de la capturada. Si un valor se lee como una ruta, se pide `/etc/passwd`, y el
  archivo en la respuesta es la prueba; en lo que puede cambiar datos,
  `/proc/version`, que nada puede cambiar. En un inicio de sesión, un operador
  como `{"$eq":"bob"}` cuenta junto a uno que ninguna base de datos conoce. Si
  la respuesta lleva a un valor, la prueba es que un navegador iría a otro host,
  y si lo tiene una cabecera, que un salto de línea crea una cabecera nueva. Con
  OAST activado, un valor que puede ser una dirección sale con una del servidor
  OAST, y un callback demuestra la llamada. Un cuerpo XML sale además con un
  DOCTYPE cuya entidad nombra un archivo del sistema o una dirección: la prueba es
  el archivo en la respuesta, o un callback que no recibe la dirección de una
  entidad que nada usa.
- `src/access/params.rs`: Guess parameters, en el diálogo de Check inputs. Cada
  petición lleva muchos nombres, y un grupo que recibe otra respuesta se divide
  por la mitad hasta que queda un nombre. Otro inventado a su lado demuestra que
  no ocurre lo mismo con cualquiera.
- `src/at_once.rs`, `web/at-once.js`: Send at once de Replay. Cada petición sale
  como la envía Replay, y un hook en el reqwest incluido en el repositorio
  retiene su final hasta que están las demás. `src/access/change/at_once.rs`
  mira una página antes y después de ellas, e indica qué cambió en ella.
- `src/report.rs`: un hallazgo en Markdown, para el menú de Findings,
  `sniper-cli` y el agente.
- `src/response_changes.rs`, `web/replay-changes.js`: qué difiere entre dos
  respuestas. El botón Changes de Replay, `sniper-cli` y el agente usan la misma
  función; la ventana solo busca el lugar de cada cambio en el texto que
  muestra.
- `src/tcp_capture.rs`, `web/tcp-capture.js`: relé TCP y UDP. Los listeners de
  cada sesión reenvían cada uno a un destino, en loopback o —para dispositivos
  autorizados— en todas las interfaces; pueden descifrar TLS con la CA de
  Sniper. El proxy le entrega los túneles CONNECT que no llevan HTTP,
  descifrados si van en TLS, y los túneles passthrough (`serve_connect_tunnel`
  en `src/proxy.rs`). Registra las lecturas de cada dirección con vistas previas
  acotadas, retiene rangos de lectura para Intercept, repite una conversación en
  Replay y guarda un registro por conexión en `tcp-history/` de la sesión.
- `src/agent.rs`, `src/agent/` y `web/agent.js`: el agente junto a la sesión.
  Sniper ejecuta el Claude Code, Codex, OMP u OpenCode instalado con sus propias
  herramientas desactivadas; el agente llega a Sniper por `sniper-cli mcp`, con
  un token de esa ejecución. El servidor decide qué se envía según el ajuste de
  la sesión, Scope y la respuesta de la persona, y lo comprueba de nuevo justo
  antes de enviar. Véase [Agent panel](../integrations/agent-panel.md).
- `src/service_map*.rs`, `web/service-map.js`: Service Map, una proyección
  acotada bajo demanda del historial retenido. No inicia descubrimiento en red
  ni mantiene índice persistente; ver [Service Map](../integrations/service-map.md).
- `src/api.rs`: APIs de registros y detalles, UI incrustada, descarga de CA raíz
  y autenticación para listeners de UI fuera de loopback.
- `src/bin/sniper-desktop.rs`: ejecuta los listeners de proxy y UI en un solo
  proceso y abre la interfaz en una ventana nativa.
- `src/bin/sniper-cli.rs`: la CLI basada en JSON.
- `src/platform.rs`: directorio de datos compartido por escritorio, servidor y
  CLI, además de bloqueos de archivo en Windows, identidad de proceso y
  operaciones de persistencia.
- `web/`: la SPA del frontend. Una ventana muestra una sesión, que no tiene por
  qué ser aquella donde registra el listener del proxy: lee y escribe por ID de
  sesión, y hacer clic en una sesión solo cambia lo que muestra la ventana.
- `packaging/macos/`, `packaging/skills/`: scripts de empaquetado `.app` y
  `.dmg`, y las plantillas de skills para Claude y Codex.

## Acceso a la interfaz

Los clientes de UI en la misma máquina son de confianza, así que la ventana de
escritorio y `sniper-cli` no necesitan credenciales. Un listener de UI fuera de
loopback autentica a clientes de otros equipos antes de servir recursos o rutas
de API. El token inicial se genera en memoria, se imprime una vez al arrancar y
se consume en el primer uso. Se intercambia por una cookie de sesión `HttpOnly`
y `SameSite` que caduca al terminar el proceso del servidor.

## Persistencia

El contenido de los archivos se sincroniza antes de reemplazarlos. Unix
sincroniza también el directorio padre; Windows no tiene equivalente, así que
usa renombrados con escritura directa (write-through). En Windows, los workers
de diario (journal) cierran sus manejadores antes de confirmar comandos, porque
un diario abierto impide renombrar el directorio de sesión para eliminarlo. La
rotación usa un manejador de escritura separado porque uno de solo anexado no
puede truncar un archivo. Las reescrituras de instantáneas cierran su lector de
origen antes de sustituir el archivo.

### Recuperación del espacio de trabajo y las preferencias

Al cargar una sesión, Sniper revisa las copias del espacio de trabajo de la
revisión más alta a la más baja y usa la primera válida. Con la misma revisión
gana `workspace.json`, después `state.json` y por último la copia de
`snapshot.json`. `state.json` solo tiene una copia mientras `workspace.json`
falta o es más antiguo. Un `state.json` anterior a `snapshot.json` sigue sin
tenerse en cuenta, por compatibilidad con versiones antiguas. Un espacio de
trabajo válido y más reciente sin pestañas las deja cerradas.

Una carga que permite escribir conserva un `workspace.json` dañado como
`.workspace.corrupt-<UUID>.json` antes de recurrir a otra copia. Las cargas de
solo lectura dejan los archivos como están. Un error de E/S al leer un archivo
JSON de la sesión, o una copia de seguridad fallida, detiene la carga para que
un guardado posterior no sobrescriba la única copia.

En `ui-settings.json`, la tarea de escritura completa el guardado aunque la
ventana se desconecte: reemplaza el archivo, publica el cambio en memoria y
sincroniza el directorio. Si falla la sincronización del directorio, se informa
a quien hizo la llamada. Los cambios posteriores siguen usando la revisión ya
visible en disco.

### Eliminación interrumpida de sesiones

Eliminar una sesión mueve su almacenamiento a una cuarentena
`.deleted-<session UUID>-<UUID>` y luego confirma la marca de borrado
(tombstone) en el registro. Si Sniper termina entre ambos pasos, o si fallan
tanto esa escritura como la reversión, el registro sigue listando la sesión. Ese
borrado nunca se confirmó, y el siguiente arranque devuelve la carpeta a su
sitio. Si la sesión ya tiene otra vez una carpeta propia, la conserva, y la que
se había apartado vuelve como sesión recuperada. Las cuarentenas de eliminaciones
confirmadas se limpian.

Junto a un registro ausente, corrupto o incompleto, nada indica si el borrado se
confirmó. El arranque se niega entonces a continuar y no cambia nada. Para
recuperar el estado, detén Sniper y haz antes una copia de seguridad de todo el
directorio de sesiones. Después, cambia el nombre de la cuarentena a
`<session UUID>` para conservar la sesión, o muévela a otro lugar.

Una sesión que no se abre no detiene a las demás. Si era la activa, Sniper
arranca con la que se abrió por última vez antes de ella. La ventana lo dice al
cargar, y el Logger nombra la que no se abrió. El siguiente arranque vuelve a
probar primero esa sesión, salvo que entretanto se haya activado otra.

## Búsqueda en el historial HTTP

El historial de escritorio añade `search_headers=true` a sus lecturas de página,
de modo que las búsquedas rápidas y avanzadas también encuentran nombres y
valores completos de cabeceras de petición y respuesta. Una coincidencia nunca
cruza el límite entre metadatos y cabeceras. La búsqueda normal en cabeceras no
distingue mayúsculas y minúsculas ASCII salvo que esté activo **Case
sensitive**. El almacén guarda en caché una cadena de cabeceras con mayúsculas
originales y otra plegada a minúsculas ASCII por registro, sin cargar cuerpos,
con un coste en memoria y carga útil proporcional al tamaño de las cabeceras.
Las páginas de UI y los resúmenes en vivo transportan ese texto. El flujo de
eventos autenticado de la UI lleva cabeceras completas porque la interfaz filtra
filas en local. Ese texto nunca se persiste ni se escribe en los registros de
eventos, y las respuestas por defecto de las listas siguen devolviendo solo
metadatos.

## Flujo de arranque y confianza

```mermaid
flowchart LR
    User["Usuario en navegador/dispositivo"] --> Proxy["Proxy de Sniper"]
    Proxy --> Special["http://sniper o https://sniper"]
    Special --> Download["Descarga de CA raíz PEM / DER"]
    Download --> Trust["Confiar en el certificado en SO/navegador"]
    Trust --> MITM["MITM HTTPS para los hosts objetivo"]
```

Sniper genera una única CA raíz local y la reutiliza entre reinicios. Tanto la
interfaz gráfica como el host `sniper` la exportan, y se usa de inmediato para
MITM HTTPS en cualquier host.

## Concesiones conocidas

- Los cuerpos de petición se recopilan por completo antes de reenviarlos. El de
  una llamada gRPC no, salvo que lo necesite Intercept o una regla Replace.
- El MITM HTTPS habla HTTP/1.1 hacia el lado del cliente, salvo con uno que solo
  ofrece HTTP/2, como los clientes gRPC.
- Las llamadas de un mismo cliente HTTP/2 comparten una conexión con el
  servidor. Una llamada que supera el límite del servidor espera ahí, y no tiene
  fila hasta que recibe respuesta o su cliente desiste.
