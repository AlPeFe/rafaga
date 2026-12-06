<p align="center">
  <img src="assets/logo.png" alt="ráfaga logo" width="144" />
</p>

<h1 align="center">ráfaga</h1>

<p align="center">
  <strong>Visor de imágenes ultrarrápido, minimalista y de solo lectura para Linux, escrito en Rust.</strong><br/>
  Diseñado para fotografía <strong>Fujifilm RAW (<code>.RAF</code>) + JPEG</strong> de alta resolución, con soporte nativo para <strong>PNG</strong> y <strong>WebP</strong>.
</p>

<p align="center">
  <img src="https://img.shields.io/badge/version-0.3.0-161618?style=flat-square" alt="version 0.3.0" />
  <img src="https://img.shields.io/badge/rust-edition%202024-161618?style=flat-square&logo=rust&logoColor=F4F1EA" alt="Rust" />
  <img src="https://img.shields.io/badge/linux-Wayland%20%7C%20X11-161618?style=flat-square" alt="Wayland & X11" />
  <img src="https://img.shields.io/badge/formats-RAF%20·%20JPG%20·%20PNG%20·%20WebP-D93829?style=flat-square" alt="Formats" />
  <img src="https://img.shields.io/badge/files-100%25%20read--only-2E7D32?style=flat-square" alt="Read-Only" />
</p>

<p align="center">
  <a href="#por-qué-ráfaga">Por qué ráfaga</a> ·
  <a href="#características">Características</a> ·
  <a href="#benchmarks-reales">Benchmarks</a> ·
  <a href="#arquitectura">Arquitectura</a> ·
  <a href="#controles-y-atajos">Controles</a> ·
  <a href="#instalación">Instalación</a>
</p>

---

## Por qué ráfaga

Abrir carpetas de cámaras Fujifilm recientes (como **X100VI / X-T5 / X-H2**, sensores X-Trans V de **40 MP** con archivos `.RAF` de ~84 MB y `.JPG` de ~25 MB) en visores genéricos de escritorio en Linux suele acabar en congelamientos, ventiladores al máximo o directamente crashes:

- Al abrir un `.RAF`, visores como Gwenview leen los 84 MB completos y lanzan `libraw` en demosaicing completo multipasada (**~5 segundos**, **34 s de CPU** y **1,2 GB de RAM** por disparo).
- Incluso al abrir un simple `.JPG` en una tarjeta SD con pares `JPG+RAF`, Gwenview precarga el `.RAF` adyacente a través de `libraw`, disparando **5–7 segundos de espera** y **1,4 GB de RAM**.

**`ráfaga`** nace para resolver exactamente eso: velocidad instantánea, consumo contenido de memoria y respeto absoluto por tus archivos originales.

---

## Características

- **100% solo lectura:** abre todos los archivos exclusivamente con `File::open`. Nunca modifica, renombra ni borra tus fotos.
- **Revelado `.RAF` progresivo y real (sin simulación de película Fuji):**
  1. **Fase 1 (~100 ms):** salta quirúrgicamente a la cabecera Fujifilm (`0x54`/`0x58`) y muestra el preview embebido al instante.
  2. **Fase 2 (~100–200 ms en caliente):** revela en paralelo el **RAW real del sensor X-Trans** vía `libraw_r` multihilo (~10 MP reales, más resolución que 4K, neutro y sin perfil Fuji horneado) y lo sustituye sin parpadeos.
  3. **Tecla `D`:** alterna al vuelo entre **RAW real rápido (~10 MP)**, **RAW real 1:1 (40 MP completo)** y **Preview Fuji**.
  4. **A prueba de archivos corruptos:** validación estricta de límites de cabecera y *fallback* limpio al preview si `libraw` rechaza un fichero dañado.
- **Flujo nativo para pares `JPG + RAF`:**
  - Agrupa automáticamente pares con el mismo nombre base (`DSCF1672.JPG` + `DSCF1672.RAF`) para no ver cada foto duplicada.
  - Alterna al instante con **`R`** (o haciendo clic en las insignias `[JPG]` / `[RAF]`) conservando zoom, encuadre y rotación.
  - Al navegar por `.JPG`, **nunca** lee los 84 MB de los `.RAF` vecinos en segundo plano.
- **Motor *zero-copy* con `libjpeg-turbo` (AVX2) + escala DCT 1/2 progresiva:**
  - Los `.JPG` de 40 MP se decodifican directamente a 10 MP nativos por DCT (~30 ms, 1/4 de RAM y VRAM) y suben automáticamente a **40 MP 1:1** en cuanto haces zoom (>55% o tecla `1`).
  - Tanto `libjpeg-turbo` como `libraw_r` escriben los píxeles directamente en el `Vec<Color32>` final sin copias intermedias ni bucles innecesarios de premultiplicación alpha.
- **Renderizado GPU fiel y fluido (OpenGL nativo en Wayland y X11):**
  - **Mipmaps trilineales por hardware (`GL_LINEAR_MIPMAP_LINEAR`)**: elimina el *aliasing* y el grano artificialmente exagerado al ajustar fotos de 40 MP a ventana, conservando el nivel 0 (píxeles originales intactos) al hacer zoom 1:1.
  - **Rotación EXIF y manual en GPU (0 ms, 0 bytes en CPU)**: las fotos verticales no se rotan en CPU ni duplican buffers.
- **Soporte nativo para PNG y WebP** con fondo ajedrezado oscuro sutil para visualizar transparencias.
- **Escaneo de carpeta asíncrono y caché acotada:** abre la foto al instante incluso en tarjetas SD con miles de archivos, con un tope estricto de **220 MiB de RAM** y **4 texturas en GPU**.
- **Interfaz mínima y sin distracciones:** barra EXIF discreta (`I`), botones rápidos de rotación (`↺` / `↻`) y una leyenda lateral semitransparente ocultable (`H`).

---

## Benchmarks reales

Mediciones realizadas en **Linux / KDE Plasma (Wayland)** sobre una tarjeta SD real de **Fujifilm X100VI** (`DCIM/102_FUJI`):

- **Contenido de la SD:** **1.342 archivos (71 GB)** — 669 pares `JPG+RAF` (`DSCF1678.RAF` de **83,6 MB** + `DSCF1678.JPG` de **24,8 MB**, `7728×5152` = 40 MP).
- **Extras 4K:** imágenes reales `3840×2560` en PNG y WebP.
- **Metodología:** tiempo de pared (*wall time*) desde el lanzamiento del proceso en Wayland hasta completar lectura, decodificación, subida a GPU con mipmaps trilineales y reposo de CPU + I/O (mediana de 3 ejecuciones en caliente; se incluyen también mediciones de 1.ª apertura en frío desde la SD).

```mermaid
xychart-beta
    title "Tiempo total de apertura y carga (ms, menor es mejor)"
    x-axis ["84MB RAF (SD)", "25MB JPG 40MP (SD)", "4K PNG", "4K WebP"]
    y-axis "Milisegundos (ms)" 0 --> 5200
    bar "rafaga v0.3" [286, 375, 183, 314]
    bar "Gwenview 26.08" [4982, 5026, 539, 589]
```

### 1. `ráfaga v0.3` vs `Gwenview 26.08.3` (mediana de 3 pasadas en caliente)

| Escenario | Visor | Tiempo total | CPU total (todos los núcleos) | Pico RAM (`VmHWM`) | Mejora de `ráfaga v0.3` |
| --- | --- | ---: | ---: | ---: | --- |
| **83,6 MB `.RAF` RAW real (SD 1.342 arch.)** | **`ráfaga v0.3`** | **286 ms** *(RAW real + JPG par + ±1)* | **830 ms** | **477 MB** | **17,4× más rápido** · **40,6× menos CPU** · **2,5× menos RAM** |
| **83,6 MB `.RAF` RAW real (SD 1.342 arch.)** | `Gwenview` | 4.982 ms | 33.700 ms | 1.175 MB | — |
| **24,8 MB `.JPG` 40 MP (SD 1.342 arch.)** | **`ráfaga v0.3`** | **375 ms** *(con precarga ±1)* | **610 ms** | **391 MB** | **13,4× más rápido** · **56,1× menos CPU** · **3,6× menos RAM** |
| **24,8 MB `.JPG` 40 MP (SD 1.342 arch.)** | `Gwenview` | 5.026 ms | 34.240 ms | 1.409 MB | — |
| **4K PNG (`3840×2560`, solo)** | **`ráfaga v0.3`** | **183 ms** | **180 ms** | **215 MB** | **2,9× más rápido** |
| **4K PNG (`3840×2560`, solo)** | `Gwenview` | 539 ms | 450 ms | 232 MB | — |
| **4K WebP (`3840×2560`, solo)** | **`ráfaga v0.3`** | **314 ms** | **310 ms** | **217 MB** | **1,9× más rápido** |
| **4K WebP (`3840×2560`, solo)** | `Gwenview` | 589 ms | 420 ms | 230 MB | — |

### 2. Impacto de las optimizaciones `v0.2` → `v0.3` (mismo archivo en SD)

| Escenario | `v0.2` (`zune-jpeg` + rotación CPU) | `v0.3` (*zero-copy* AVX2 + DCT 1/2 + EXIF GPU) | Ganancia `v0.2 → v0.3` |
| --- | ---: | ---: | --- |
| **83,6 MB `.RAF` RAW real (SD)** | 484 ms · 1.490 ms CPU · 818 MB RAM | **286 ms · 830 ms CPU · 477 MB RAM** | **−41% tiempo · −44% CPU · −42% RAM** |
| **24,8 MB `.JPG` 40 MP (SD)** | 542 ms · 1.020 ms CPU · 904 MB RAM | **375 ms · 610 ms CPU · 391 MB RAM** | **−31% tiempo · −40% CPU · −57% RAM** |

### 3. Modo Preview Fuji (`D`) y 1.ª apertura en frío desde la tarjeta SD

En modo preview (leyendo únicamente los ~5,3 MB del JPEG embebido de 13 MP dentro del `.RAF` de 83,3 MB) y midiendo apertura en frío directa desde la SD:

| Escenario | Visor | 1.ª apertura (frío SD) | Mediana (caliente) | I/O leído | Diferencia |
| --- | --- | ---: | ---: | ---: | --- |
| **83 MB `.RAF` (solo, preview)** | **`ráfaga`** | — | **143 ms** | **5,5 MB** | **32× más rápido** · **15× menos I/O** |
| **83 MB `.RAF` (solo)** | `Gwenview` | — | 4.581 ms | 84,6 MB | — |
| **83 MB `.RAF` (SD 1.342, preview)** | **`ráfaga`** | **418 ms** | **266 ms** | **41,3 MB** | **21× más rápido** (caliente) · **14,6×** (frío) |
| **83 MB `.RAF` (SD 1.342)** | `Gwenview` | 6.116 ms *(100,7 MB físicos SD)* | 5.577 ms | 111,3 MB | — |
| **25 MB `.JPG` (SD 1.342)** | **`ráfaga`** | **500 ms** | **464 ms** | **80,2 MB** | **10,8× más rápido** (caliente) · **14,5×** (frío) |
| **25 MB `.JPG` (SD 1.342)** | `Gwenview` | 7.243 ms | 5.002 ms | 111,1 MB | — |

### Por qué es tanta la diferencia

1. **Demosaicing progresivo vs fuerza bruta:** Gwenview invoca `libraw` en demosaicing completo de 40 MP multipasada (~34 s de CPU) para cada `.RAF`. `ráfaga` pinta primero el preview embebido al instante y revela en paralelo el RAW real en modo rápido (~10 MP, ~99 ms warm) o lineal completo (40 MP, ~428 ms warm).
2. **Aislamiento de `.RAF` al ver `.JPG`:** al abrir un `.JPG` en una carpeta con pares `JPG+RAF`, Gwenview precarga el `.RAF` adyacente (5 s y 1,4 GB RAM). `ráfaga` solo precarga vecinos ligeros y el preview de 5 MB del `.RAF` par.
3. ***Zero-copy* real + GPU:** `libjpeg-turbo` (AVX2) y `libraw_r` escriben directo en el `Vec<Color32>` final mediante callback, la orientación EXIF se aplica por coordenadas UV en GPU (0 ms) y los `.JPG` de 40 MP usan escala DCT 1/2 hasta que haces zoom.

---

## Arquitectura

```mermaid
flowchart LR
    SD["Archivo en disco / SD<br/>(100% solo lectura)"] -->|"JPG / RAF preview"| J["libjpeg-turbo (AVX2)<br/>DCT 1/2 o 1:1 zero-copy"]
    SD -->|"RAF RAW real"| R["libraw_r (multihilo)<br/>10 MP rápido o 40 MP lineal"]
    SD -->|"PNG / WebP"| I["image crate<br/>RGBA con alpha"]
    J --> C["Caché LRU acotada<br/>(220 MiB · 2 workers)"]
    R --> C
    I --> C
    C --> G["OpenGL (eframe / glow)<br/>4 texturas · mipmaps trilineales · UV EXIF"]
```

| Archivo | Responsabilidad |
| --- | --- |
| [`src/main.rs`](src/main.rs) | CLI, configuración de ventana Wayland/X11 e icono incrustado |
| [`src/app.rs`](src/app.rs) | Renderizado GPU, mipmaps trilineales, zoom anclado al cursor, rotación UV, HUD y leyenda lateral |
| [`src/decoder.rs`](src/decoder.rs) | Extractor quirúrgico de cabecera `.RAF`, EXIF (`kamadak-exif`), JPEG progresivo, RAW real, PNG y WebP |
| [`src/native_decoders.c`](src/native_decoders.c) | Shim C *zero-copy* seguro (`setjmp` + callback directo a `Vec<Color32>`) para `libjpeg-turbo` y `libraw_r` |
| [`src/cache.rs`](src/cache.rs) | Pool de 2 hilos con prioridad por generación, *upgrades* bajo demanda y expulsión LRU acotada |
| [`src/library.rs`](src/library.rs) | Escaneo asíncrono, ordenación natural, emparejamiento `JPG+RAF` y modos de filtrado |

---

## Controles y atajos

Incluye una **leyenda lateral compacta y semitransparente** en la esquina inferior derecha (ocultable con `H` o `×`).

| Control | Acción |
| --- | --- |
| `←` / `→`, `Retroceso` / `Espacio`, `RePág` / `AvPág` | Foto anterior / siguiente |
| `Home` / `End` | Primera / última foto |
| `R` o clic en `[JPG]` / `[RAF]` | Alternar entre `.JPG` y `.RAF` en pares manteniendo zoom, pan y rotación |
| `D` o clic en la insignia RAW | Cambiar modo de `.RAF`: *RAW real (~10 MP)* → *RAW 1:1 (40 MP)* → *Preview Fuji* |
| `M` | Filtrar carpeta: *Agrupados (JPG+RAF)* → *Todos* → *Solo JPG* → *Solo RAF* |
| `[` / `]` (o `,` / `.`) y botones `↺` / `↻` | Rotar vista 90° en GPU (solo visual, sin modificar el archivo) |
| Rueda del ratón / `+` / `-` | Zoom suave anclado al cursor (sube a 40 MP 1:1 automáticamente al >55%) |
| Arrastrar con clic izquierdo | Mover imagen (*pan*) |
| `0` o `F` | Ajustar a la ventana |
| `1` | Zoom 100% (1:1 real) |
| `F11` o doble clic | Pantalla completa |
| `I` | Mostrar / ocultar barra EXIF inferior |
| `H` o `?` | Mostrar / ocultar leyenda lateral |
| `Esc` o `Q` | Salir |

---

## Instalación

### 1. Dependencias del sistema

- **Arch / CachyOS / Manjaro:**
  ```bash
  sudo pacman -S rust libjpeg-turbo libraw
  ```
- **Fedora:**
  ```bash
  sudo dnf install rust cargo libjpeg-turbo-devel LibRaw-devel
  ```
- **Debian / Ubuntu:**
  ```bash
  sudo apt install cargo libjpeg-turbo8-dev libraw-dev
  ```

### 2. Compilar e instalar

```bash
git clone https://github.com/AlPeFe/rafaga.git
cd rafaga
cargo build --release

mkdir -p ~/.local/bin ~/.local/share/applications ~/.local/share/icons/hicolor/256x256/apps
ln -sf "$(pwd)/target/release/rafaga" ~/.local/bin/rafaga
cp assets/logo.png ~/.local/share/icons/hicolor/256x256/apps/rafaga.png
cp assets/rafaga.desktop ~/.local/share/applications/rafaga.desktop
update-desktop-database ~/.local/share/applications
```

### 3. Asociar como visor predeterminado en Linux (`xdg-mime`)

```bash
xdg-mime default rafaga.desktop image/x-fuji-raf
xdg-mime default rafaga.desktop image/jpeg
xdg-mime default rafaga.desktop image/png
xdg-mime default rafaga.desktop image/webp
```

Para volver a Gwenview en cualquier formato:

```bash
xdg-mime default org.kde.gwenview.desktop image/jpeg
```

### 4. Uso desde terminal

```bash
rafaga foto.RAF
rafaga foto.JPG
rafaga /ruta/a/tu/carpeta_o_SD/
```
