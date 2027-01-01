<p align="center">
  <img src="../../web/sniper-logo-wide.png" width="360" alt="Sniper — proxy web de código abierto para macOS, Windows y Linux" />
</p>

<p align="center">
  <strong>Intercepting Proxy de código abierto para pruebas de seguridad web en macOS, Windows y Linux</strong><br/>
  One Rust binary, UI built in.
</p>

<p align="center">
  <a href="https://github.com/sm1ee/Sniper/releases/latest"><img src="https://img.shields.io/badge/release-latest-d4a017?style=flat-square&labelColor=1c1c1c" alt="Release" /></a>
  <img src="https://img.shields.io/badge/lang-Rust-orange?style=flat-square&logo=rust" alt="Rust" />
  <a href="https://github.com/sm1ee/Sniper/releases/latest"><img src="https://img.shields.io/badge/platform-macOS-blue?style=flat-square&logo=apple" alt="macOS" /></a>
  <a href="https://github.com/sm1ee/Sniper/releases/latest"><img src="https://img.shields.io/badge/platform-Windows-blue?style=flat-square" alt="Windows" /></a>
  <a href="https://github.com/sm1ee/Sniper/releases/latest"><img src="https://img.shields.io/badge/platform-Debian_13-blue?style=flat-square&logo=debian" alt="Debian 13" /></a>
  <a href="../../LICENSE"><img src="https://img.shields.io/badge/license-MIT-green?style=flat-square" alt="MIT License" /></a>
</p>

<p align="center">
  <a href="../../README.md">English</a> ·
  <a href="README.ko.md">한국어</a> ·
  <a href="README.ja.md">日本語</a> ·
  <a href="README.zh-CN.md">简体中文</a> ·
  <strong>Español</strong>
</p>

<p align="center">
  <a href="https://smlee.io/Sniper/es/#sniper-demo"><strong>▶ Prueba la Live demo</strong></a><br/>
  <sub>Usa Intercept, Replay, Fuzzer y más desde tu navegador, sin instalar nada. Funciona con datos simulados, así que puede diferir de la app real.</sub>
</p>

<p align="center">
  <img src="../../web/screenshot.png" width="800" alt="Historial HTTP de Sniper con tráfico sintético de example.com: la lista de sesiones con una sesión fijada y dos grupos, una petición POST /v1/cart con color y nota, y su petición y respuesta" />
</p>

<p align="center">
  <img src="../../web/screenshot-agent.png" width="800" alt="HTTP con el panel Agent abierto: una pregunta sobre el carrito, lo que leyó el agente, su respuesta y una tarjeta que pregunta antes de enviar una petición a api.example.com" />
</p>

<p align="center">
  <img src="../../web/screenshot-map.png" width="800" alt="La herramienta Map sobre el mismo tráfico: los clientes de navegador y curl, los orígenes de la tienda con los servidores, frameworks y mecanismos de inicio de sesión detectados, y los endpoints de www.example.com en el inspector" />
</p>

<p align="center">
  <img src="../../web/architecture.svg" width="800" alt="Cómo encaja Sniper: navegadores, operador y agentes de IA llegan al mismo núcleo de Sniper —mediante el proxy MITM con un puerto por sesión, la aplicación de escritorio, su panel Agent, que ejecuta Claude Code, Codex, OMP u OpenCode junto a una sesión, y sniper-cli— y el núcleo registra varias sesiones en paralelo y guarda cada una en disco" />
</p>

---

## ¿Qué es Sniper?

Sniper captura, retiene, edita y reenvía el tráfico HTTP y HTTPS entre un
navegador y los sitios que pruebas. Se ejecuta en macOS, Windows y Linux
(Debian 13) como un único binario en Rust con la interfaz integrada.
`sniper-cli` ejecuta las mismas operaciones en JSON, para que scripts y agentes
de programación como Claude Code y Codex también puedan usarlo.

## Instalación

### macOS

Instala con Homebrew, que también añade `sniper-cli` a tu `PATH`:

```bash
brew install --cask sm1ee/tap/sniper
```

O descarga el último `.dmg` desde
[Releases](https://github.com/sm1ee/Sniper/releases/latest) y arrastra Sniper a
Aplicaciones. Las versiones tienen firma ad-hoc y no están notarizadas, así que
el primer inicio puede requerir **Abrir de todos modos** en Ajustes del Sistema
▸ Privacidad y seguridad.

### Windows

Descarga el último `-setup.exe` desde
[Releases](https://github.com/sm1ee/Sniper/releases/latest) y ejecútalo, o
extrae el `.zip` portable y abre `sniper-desktop.exe` (Windows x64). Las
versiones no están firmadas, así que comprueba primero cada archivo contra el
`.sha256` que lo acompaña con `Get-FileHash`.
[Configuración en Windows](../../packaging/windows/README.md) cubre WebView2,
requisitos de ejecución, certificados HTTPS y compilación desde el código fuente.

### Linux

Se admite Debian 13 (trixie) en x86_64 con X11 desde la v0.3.1. Descarga el
`.deb` o el `.tar.gz` portable de la
[última versión](https://github.com/sm1ee/Sniper/releases/latest) y compruébalo
contra su `.sha256`. No se admiten Ubuntu ni otras distribuciones o versiones de
Debian, ARM, Wayland nativo ni XWayland.
[Instalación en Linux](../../packaging/linux/README.md) detalla los requisitos
de GTK 3 y WebKitGTK 4.1 y cómo compilar desde el código fuente.

### Sin ventana

El servidor sin ventana ejecuta el proxy y sirve la interfaz en
`http://127.0.0.1:23001`: `sniper-server` en macOS (dentro de la app y en el
`PATH` con Homebrew), `sniper` en Windows y Linux. `sniper-cli` lo localiza a
través del directorio de datos. Permanece en primer plano, así que pásalo tú
mismo a segundo plano:

```bash
nohup sniper-server > ~/sniper-server.log 2>&1 &
```

Solo un proceso puede usar un directorio de datos a la vez. Para ejecutarlo
junto a la aplicación de escritorio, dale su propio `SNIPER_DATA_DIR`.

### Compilar desde el código fuente

```bash
cargo run --bin sniper-desktop   # Aplicación de escritorio
cargo run --bin sniper           # Proxy sin ventana + servidor de UI
cargo run --bin sniper-cli       # CLI
cargo test                       # Pruebas
node --test tests/*.test.cjs      # Regresiones del frontend con fixtures (Node.js 18+)
./packaging/macos/release-macos.sh   # .app + .dmg para macOS
```

## Inicio rápido

1. Descarga y abre Sniper.
2. Pulsa **Open browser** en la barra superior. Ese navegador ya envía su
   tráfico por Sniper y confía en su certificado
   ([qué navegadores](../es/guides/http-debugging.md#or-open-a-browser-that-is-already-wired)).
   Si prefieres tu propio navegador, configura su proxy HTTP (no SOCKS) en
   `127.0.0.1:8080` y abre `https://sniper` para descargar y confiar en la CA
   raíz.
3. Navega. Las peticiones aparecen en el historial HTTP.

Valores por defecto: proxy en `127.0.0.1:8080`, interfaz del servidor sin
ventana en `127.0.0.1:23001`.

## Funciones

| Categoría | Qué incluye |
|---|---|
| **Proxy** | Reenvío HTTP, MITM HTTPS, llamadas gRPC, cadena de proxy upstream HTTP/SOCKS5 con credenciales, CA raíz persistente, página de certificado `https://sniper`. **Connect elsewhere** lleva un host a otro servidor y deja su nombre en la petición y en TLS |
| **Browsers** | Un clic abre un navegador conectado al proxy y a la CA, que también puede controlar un agente de IA |
| **Capture** | Historial HTTP, sesiones WebSocket en cuyas tramas se puede buscar, cola de interceptación, renderizado de respuestas HTML e imágenes en sandbox. **hosts not read** lista los hosts cuyo HTTPS Sniper no pudo leer, y por qué. **Import…** trae un archivo HAR o peticiones guardadas desde Burp, y **Save as HAR** guarda uno con los inicios de sesión que Sniper conoce ocultos. **Replace** cambia mensajes por regla: buscar y reemplazar, o un [script](../es/guides/http-debugging.md#a-rule-as-a-script) en JavaScript que puede firmar, descifrar, responder o descartar |
| **TCP** | Relés para protocolos no HTTP: listeners TCP o UDP hacia un destino, con descifrado TLS y acceso desde otros dispositivos si lo permites, además de túneles CONNECT que no llevan HTTP, descifrados si van en TLS. Cada conexión se lee como conversación en Hex o Texto, dividida en mensajes y buscable; Intercept retiene, edita, reenvía o descarta lecturas, y Replay las vuelve a enviar ([guía](../guides/tcp-relay.md)) |
| **Findings** | Comprobaciones pasivas de datos sensibles, código fuente y archivos que entrega un servidor, errores y páginas de depuración de cada lenguaje, CORS, cabeceras faltantes, problemas de JWT y los endpoints de gestión y direcciones de backend que detecta Service Map. Una entrada por problema y sitio, host, endpoint o valor, y las de un mismo problema en un host son una sola fila que se despliega; **Rescan** vuelve a revisar el tráfico capturado. **Check inputs…**, en el menú de una petición, envía signos inofensivos en cada uno de sus valores y muestra los que hacen tropezar al servidor, también el que abre un archivo, redirige a otro sitio, escribe una cabecera o se lee como operador de una base de datos. **Guess parameters…** prueba unos 1450 nombres, o 104 cabeceras, en un GET y muestra los que cambian la respuesta. **Add finding…** anota uno tuyo. **Copy report** redacta un hallazgo con su petición, sin los datos de inicio de sesión |
| **Scan ▸ Recon** | Descubrimiento de endpoints por sesión con un rastreador limitado al Scope, urlscan y Wayback, con consentimiento por servicio externo y límites opcionales |
| **Scan ▸ Active scan** | Plantillas comunitarias de Nuclei: las plantillas activadas revisan el tráfico capturado dentro del Scope sin enviar nada; un escaneo manual envía las que elijas a los destinos que indiques |
| **Scan ▸ Access** | **Check access…**, en el menú de una petición, la envía, o envía una por cada endpoint de la lista, con tus otras cuentas y sin sesión iniciada, e indica quién recibe los mismos datos. Solo salen GET, HEAD y consultas GraphQL. **Through a cache** pregunta además si una caché entrega tu página a cualquiera. **Try ways around…**, en un 401 o 403, escribe la dirección de hasta 24 formas más y muestra solo las que lo evitan. **Try as another site…** dice si una página de otro sitio puede leer una respuesta con tus cookies. **Check token…** dice si el servidor acepta un JWT que nadie firmó |
| **Sign-ins** | **Save sign-in…** guarda con un nombre las cookies y cabeceras de inicio de sesión de una petición. Replay, Check access, `sniper-cli` y el agente usan la cuenta por ese nombre |
| **Known vulnerabilities** | Avisos para versiones detectadas de librerías frontend, a partir de retire.js, CISA KEV y FIRST EPSS descargados una vez al día y contrastados en local: hallazgos Info e insignias en Service Map, pistas para confirmar |
| **Replay** | Edita y reenvía cualquier petición capturada, sobrescribe host y puerto y renderiza la respuesta. Sobre HTTP/1.x cada byte sale como lo escribiste. **Changes** marca lo que difiere de la respuesta anterior. Las pestañas relacionadas van en grupos que se pliegan. **Send at once…**, en el menú junto a Send, envía una petición hasta 50 veces para que todas lleguen en el mismo momento, o cada pestaña de un grupo una vez, y dice qué muestra una página antes y después. **Check change…**, en el mismo menú, envía una escritura una sola vez como otra cuenta o como otro sitio y dice si después su dueño recibe algo distinto. Ahí mismo, **Also send** añade un campo que la página muestra, como `role`, y dice si el servidor lo aceptó. **Fields** lee cuerpos Protobuf (sin esquema), MessagePack, CBOR, gRPC y gRPC-Web, y edita campos de peticiones Protobuf, MessagePack y CBOR. **GraphQL** muestra la consulta de una petición con sus saltos de línea y las variables, y escribe de vuelta lo que edites. Un cuerpo no textual, como una subida de archivo, se edita un carácter por byte —como en la vista Raw de Burp— y los bytes sin tocar se envían intactos. El texto en un juego de caracteres que su tipo nombra, como EUC-KR, se edita como texto y se envía en ese juego. **Import cURL** lee formularios `-F` |
| **Fuzzer** | Listas de payloads enviadas en posiciones marcadas (Sniper, Battering ram o Pitchfork, con una lista por posición), incluso dentro de un cuerpo binario como una subida de archivo, en segundo plano con progreso, Stop, retardo entre peticiones y parada al coincidir una respuesta. Ordena los resultados por Odd para ver primero los que respondieron distinto, o selecciona un valor en una respuesta y muéstralo en una columna para cada resultado |
| **Tools** | Decodificación, codificación, hashes, lectura y firma de JWT y transformaciones de datos |
| **Sessions** | Espacios de trabajo separados, cada uno con sus registros, Scope y estado, listados junto a cada herramienta: un clic muestra una sesión y su fila indica desde dónde recibe, peticiones retenidas y tareas activas o terminadas. Una sesión puede capturar por un puerto propio mientras las demás también capturan, con su propio navegador y listeners TCP. La lista agrupa, fija y ordena sesiones, y permite elegir qué mostrar bajo el nombre: dominios, última captura, fecha de creación o peticiones |
| **Scope** | Filtros de hosts y comodines junto a los hosts y rutas capturados, y un interruptor que impide que salgan peticiones a cualquier otro host |
| **Map** | Service Map pasivo de los orígenes capturados, cómo se relacionan y las APIs que exponen. **Not called** lista endpoints que nombran los scripts, formularios y documentos OpenAPI capturados, un esquema GraphQL o una definición de API importada, y a los que no fue ninguna petición; **Get them** carga los scripts que la aplicación nombra y no cargó, y sus source maps. Cada operación GraphQL tiene su propia fila |
| **Agent** | Ejecuta tu Claude Code, Codex, OMP u OpenCode en un panel junto a la sesión. Dile qué hacer: lee el tráfico, envía peticiones, abre páginas en un navegador y usa Scope, Sequence, el Fuzzer y las demás pantallas por ti. Tú permites cada cambio y cada envío, o dejas que envíe dentro de Scope ([guía](../integrations/agent-panel.md)) |
| **Themes** | 12 temas: 7 oscuros, 5 claros |
| **CLI** | `sniper-cli`, automatización en JSON para scripts |
| **AI Skills** | Skills para Claude Code y Codex construidas sobre `sniper-cli` |

## Capturas de pantalla

Todas tomadas en Sniper v0.5.5 con tráfico sintético de `example.com`.

### Session

Tamaño, peticiones, hallazgos, Scope, elementos fijados, reglas y escaneos de una sesión en una sola página, con una tabla de todas las sesiones en la pestaña contigua. El icono de engranaje sobre la lista de sesiones abre esta vista.

<p align="center">
  <img src="../assets/sniper-v0.5.5-session.jpg" width="800" alt="Página Session junto a la lista de sesiones: peticiones, Findings, última captura y tamaño de la sesión abierta, su Scope, hosts más activos, peticiones marcadas, escaneo manual y Findings por severidad. La lista tiene una sesión fijada, dos grupos y Default, y muestra en qué puerto recibe cada sesión" />
</p>

### Replay

Edita una petición capturada, vuelve a enviarla y lee la respuesta al lado. **Changes** marca lo que difiere de la respuesta anterior.

<p align="center">
  <img src="../assets/sniper-v0.5.5-replay.jpg" width="800" alt="Replay con dos pestañas en un grupo llamado Orders y una que abrió el agente: a la izquierda una petición POST /v1/cart con otro cupón y a la derecha su respuesta JSON 201 con los dos valores que cambiaron marcados" />
</p>

### Scan ▸ Active scan

Ejecuta plantillas de Nuclei contra los destinos que indiques; cada coincidencia se abre con el intercambio que la demuestra.

<p align="center">
  <img src="../assets/sniper-v0.5.5-scan.jpg" width="800" alt="Scan, Active scan: un escaneo manual terminado de admin.example.com con ocho plantillas y cuatro coincidencias, y la petición y respuesta coincidentes de /actuator/env" />
</p>

### Scan ▸ Access

Envía peticiones con tus otras cuentas y sin sesión iniciada, y mira quién recibe los mismos datos.

<p align="center">
  <img src="../assets/sniper-v0.5.5-access.jpg" width="800" alt="Scan, Access: nueve endpoints de Alice comprobados como Bob y sin sesión iniciada. Bob recibe los mismos datos en un pedido de Alice y su factura, y ambas respuestas están abiertas una al lado de la otra" />
</p>

### Intercept

Retén una petición antes de salir, edítala y luego reenvíala o descártala.

<p align="center">
  <img src="../assets/sniper-v0.5.5-intercept.jpg" width="800" alt="Intercept reteniendo tres peticiones: POST /v1/cart está abierta con cabeceras y cuerpo JSON para editar, y botones Drop y Forward" />
</p>

### Fuzzer

Envía listas de payloads en posiciones marcadas y compara código de estado, longitud y tiempo.
La [guía rápida de Fuzzer (한국어)](../guides/fuzzer-assisted-workflow.ko.md) muestra qué pegar, cómo marcar un valor y cómo previsualizar antes de enviar.

<p align="center">
  <img src="../assets/sniper-v0.5.5-fuzzer.jpg" width="800" alt="Fuzzer con un número de pedido marcado y resultados ordenados por Odd: primero una respuesta más larga que las demás, luego los 404, con el cliente de cada pedido en una columna" />
</p>

### Findings

Comprobaciones pasivas y coincidencias de plantillas, cada una con su evidencia resaltada. Un hallazgo del agente se puede enviar de nuevo: **Retest** indica si sigue ahí ([cómo](../integrations/agent-panel.md#checking-a-finding)).

<p align="center">
  <img src="../assets/sniper-v0.5.5-findings.jpg" width="800" alt="Findings con lo más grave primero: un problema hallado en tres sitios es una sola fila marcada ×3, y un hallazgo del agente está abierto con «Reproduced 3 of 3» y las palabras coincidentes resaltadas en su respuesta" />
</p>

### Map ▸ Flow

Las peticiones de un origen en orden cronológico, carga de página por carga de página.

<p align="center">
  <img src="../assets/sniper-v0.5.5-flow.jpg" width="800" alt="Map, Flow: el cliente, www.example.com, api.example.com, auth.example.org y static.example.net en carriles, con peticiones y redirecciones de cada carga de página en orden temporal" />
</p>

### Tools

Pegar un JWT abre la herramienta JWT: cabecera y claims decodificados, el token firmado con la clave que escribas y variantes <code>alg: none</code> listas.

<p align="center">
  <img src="../assets/sniper-v0.5.5-tools.jpg" width="800" alt="Tools con un JWT pegado: cabecera y claims decodificados, el token firmado con la clave escrita abajo y variantes alg none" />
</p>

## CLI y agentes de IA

`sniper-cli` ejecuta cada operación en JSON contra la instancia activa de Sniper.
Las escrituras requieren `--dry-run` para previsualizar o `--yes` para aplicar.

```bash
sniper-cli --output compact capture http list --limit 10
sniper-cli capture http replay --id <id> --dry-run
sniper-cli skills install --all --yes
```

El último comando instala la skill `sniper-operator` para Claude Code y Codex.
[Uso de sniper-cli](../es/guides/cli.md) explica la configuración del `PATH`, el
manifiesto y todos los contratos de la CLI.

## Documentación

| Guía | Qué cubre |
| --- | --- |
| [Depuración de HTTP con Sniper](../es/guides/http-debugging.md) | Inicio de Sniper, navegadores preconfigurados, UI desde otra máquina, cadenas de proxy, Render, Scope y Replay |
| [Uso de sniper-cli](../es/guides/cli.md) | Configuración de PATH, comandos diarios, lecturas y escrituras, skills de agentes y contratos de CLI |
| [Service Map](../integrations/service-map.md) | Mapa pasivo de orígenes capturados, clientes y APIs expuestas (en inglés) |
| [Recon](../integrations/recon.md) | Descubrimiento de endpoints, consentimiento para servicios externos y límites (en inglés) |
| [Plantillas de Nuclei](../integrations/nuclei-templates.md) | Plantillas pasivas, escaneos manuales y automáticos, qué nunca se ejecuta (en inglés) |
| [Known vulnerabilities](../integrations/known-vulnerabilities.md) | Archivos de datos, cuándo los descarga Sniper, cómo coinciden las versiones y los hallazgos (en inglés) |
| [Sniper en un harness de agentes](../es/guides/agent-harness.md) | Qué parte de un harness cubre Sniper y qué entra y sale |
| [Uso de Sniper desde Claude Code](../es/integrations/claude-code.md) | Instalación de la skill, comprobación y ejemplos de uso |
| [Uso de Sniper desde Codex](../es/integrations/codex.md) | Lo mismo para Codex y en qué se diferencian |
| [Agent panel](../integrations/agent-panel.md) | Claude Code, Codex, OMP u OpenCode junto a la sesión: qué puede enviar y qué sale de tu equipo (en inglés) |
| [Vista previa de valores decodificados](../decoded-preview.md) | Leer un token codificado sin salir del editor (en inglés) |
| [Arquitectura](../es/architecture.md) | Por qué está diseñado así, stack técnico y dónde vive cada parte |
| [Contribuir](../../AGENTS.md) | Compilación, pruebas e invariantes que no deben romperse (en inglés) |

## Licencia

[MIT](../../LICENSE)
