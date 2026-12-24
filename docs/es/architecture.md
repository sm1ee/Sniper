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
- `src/scanner.rs`: escáner pasivo de vulnerabilidades.
- `src/intercept.rs`, `src/match_replace.rs`: cola de interceptación de
  peticiones y reglas Replace.
- `src/fuzzer.rs`, `src/websocket.rs`: motor de fuzzing por payloads y captura
  de WebSocket.
- `src/tcp_capture.rs`, `web/tcp-capture.js`: relé TCP y UDP. Los listeners de
  cada sesión reenvían cada uno a un destino, en loopback o —para dispositivos
  autorizados— en todas las interfaces; pueden descifrar TLS con la CA de
  Sniper. El proxy le entrega túneles CONNECT que no llevan TLS ni HTTP y
  túneles passthrough (`serve_connect_tunnel` en `src/proxy.rs`). Registra las
  lecturas de cada dirección con vistas previas acotadas, retiene rangos de
  lectura para Intercept, reenvía conversaciones y guarda un registro por
  conexión en `tcp-history/` de la sesión.
- `src/agent.rs`, `src/agent/run.rs`, `web/agent.js`: el agente junto a la
  sesión. Sniper ejecuta el Claude Code o Codex instalado con sus propias
  herramientas desactivadas; solo llega a Sniper por `sniper-cli mcp`, con un
  token de esa ejecución. El servidor decide qué se envía según el ajuste de la
  sesión, Scope y la respuesta de la persona, y lo comprueba de nuevo justo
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
cruza el límite entre metadatos y cabeceras. La búsqueda normal en cabeceras
ignora mayúsculas y minúsculas ASCII salvo que esté activa la coincidencia
exacta. El almacén guarda en caché una cadena de cabeceras con mayúsculas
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

- Los cuerpos de petición se recopilan por completo antes de reenviarlos.
- El MITM HTTPS habla HTTP/1.1 hacia el lado del cliente, salvo con uno que solo
  ofrece HTTP/2, como los clientes gRPC.
