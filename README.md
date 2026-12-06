<p align="center">
  <img src="assets/logo.png" alt="rafaga logo" width="168" />
</p>

<h1 align="center">ráfaga</h1>

<p align="center">
  <strong>Visor de imágenes ultrarrápido, minimalista y de solo lectura para Linux, escrito en Rust.</strong><br/>
  Optimizado para fotografía <strong>Fujifilm RAW (<code>.RAF</code>) + JPEG</strong>, con soporte nativo para <strong>PNG</strong> y <strong>WebP</strong>.
</p>

---

## Por qué existe `rafaga`

Los visores genéricos de escritorio en Linux (como Gwenview) suelen congelarse o disparar la CPU y la RAM al abrir carpetas de cámaras Fujifilm (especialmente sensores X-Trans de 40 MP como **X100VI / X-T5 / X-H2**, con ficheros `.RAF` de ~84 MB). Incluso al abrir un `.JPG` en una tarjeta SD con pares `JPG+RAF`, Gwenview precarga el `.RAF` adyacente a través de `libraw` en demosaicing completo de 40 MP, tardando **5–7 segundos por foto** y quemando **34 segundos de CPU** y **1,4 GB de RAM**.

**`rafaga`** resuelve esto de raíz:

- **100% solo lectura:** nunca modifica, borra ni sobreescribe tus archivos originales.
- **Carga progresiva real para Fujifilm `.RAF`:**
  1. Muestra el preview embebido al instante (~100 ms leyendo solo ~5 MB del bloque embebido en `0x54`/`0x58`).
  2. En paralelo, revela el **RAW real del sensor X-Trans sin simulación de película Fuji** mediante `libraw_r` multihilo en modo rápido (~10 MP reales, más nítido que 4K, en ~100 ms en caliente).
  3. Con la tecla **`D`** alternas entre **RAW real rápido (~10 MP)**, **RAW real 1:1 (40 MP completo)** o **Preview Fuji**.
- **Emparejamiento inteligente `JPG + RAF`:** agrupa automáticamente pares (`DSCF1672.JPG` + `DSCF1672.RAF`) para no ver cada foto duplicada. Al pulsar **`R`** (o hacer clic en `[JPG]` / `[RAF]` en la esquina) alternas al instante conservando zoom, pan y rotación.
- **Sin cuello de botella al navegar en `.JPG`:** cuando navegas en `.JPG`, nunca lee los 84 MB de los `.RAF` vecinos en segundo plano.
- **Renderizado en GPU (OpenGL nativo en Wayland y X11) con mipmaps trilineales (`GL_LINEAR_MIPMAP_LINEAR`):** reescalado fiel sin *aliasing* ni grano exagerado en fotos de 40 MP, zoom fluido anclado al cursor, nitidez 1:1 intacta al 100%, rotación instantánea de 90° en GPU sin tocar el disco y fondo ajedrezado sutil para transparencias PNG/WebP.
- **Decodificación JPEG SIMD (`zune-jpeg`)** en Rust puro con rotación EXIF automática y precarga en caché acotada.

---

## Benchmarks reales (`rafaga v0.2` vs `Gwenview 26.08.3`)

Mediciones reales en **Linux / KDE Plasma (Wayland)** sobre una tarjeta SD real de **Fujifilm X100VI** (`DCIM/102_FUJI`: **1.342 archivos / 71 GB**, 669 pares `JPG+RAF` de **83,7 MB `.RAF`** + **25,7 MB `.JPG` de 40 MP**), más imágenes 4K en PNG y WebP.

> Metodología: tiempo de pared (*wall time*) desde el lanzamiento del proceso hasta completar lectura, decodificación, subida a GPU y reposo de CPU + I/O (mediana en caliente; se incluyen mediciones en frío desde la SD).

### 1. Comparativa completa por formato (mediana de 3 pasadas en caliente, con mipmaps trilineales activos)

| Escenario | Visor | Tiempo total | CPU total (todos los núcleos) | Pico RAM (`VmHWM`) | Mejora de `rafaga` |
| --- | --- | ---: | ---: | ---: | --- |
| **83,6 MB `.RAF` RAW real (SD 1.342 arch.)** | **`rafaga v0.2`** | **484 ms** *(RAW actual + siguiente + JPG par)* | **1.490 ms** | **818 MB** | **10,3× más rápido** · **22,6× menos CPU** |
| **83,6 MB `.RAF` RAW real (SD 1.342 arch.)** | `Gwenview` | 4.982 ms | 33.700 ms | 1.175 MB | — |
| **24,8 MB `.JPG` 40 MP (SD 1.342 arch.)** | **`rafaga v0.2`** | **542 ms** *(con precarga ±1)* | **1.020 ms** | **904 MB** | **9,3× más rápido** · **33,6× menos CPU** |
| **24,8 MB `.JPG` 40 MP (SD 1.342 arch.)** | `Gwenview` | 5.026 ms | 34.240 ms | 1.409 MB | — |
| **4K PNG (solo, `3840×2560`)** | **`rafaga v0.2`** | **183 ms** | **180 ms** | **216 MB** | **2,9× más rápido** |
| **4K PNG (solo, `3840×2560`)** | `Gwenview` | 539 ms | 450 ms | 232 MB | — |
| **4K WebP (solo, `3840×2560`)** | **`rafaga v0.2`** | **305 ms** | **310 ms** | **229 MB** | **1,9× más rápido** |
| **4K WebP (solo, `3840×2560`)** | `Gwenview` | 589 ms | 420 ms | 230 MB | — |

### 2. Modo ultra-ligero / preview `.RAF` y apertura en frío desde tarjeta SD

En modo preview (`D` → *Preview Fuji*, leyendo solo los ~5,3 MB del JPEG embebido de 13 MP dentro del `.RAF` de 83,3 MB) y en apertura en frío directa desde la SD:

| Escenario | Visor | 1.ª apertura (frío SD) | Mediana (caliente) | I/O leído | Diferencia |
| --- | --- | ---: | ---: | ---: | --- |
| **83 MB `.RAF` (solo, preview)** | **`rafaga`** | — | **143 ms** | **5,5 MB** | **32× más rápido** · **15× menos I/O** |
| **83 MB `.RAF` (solo)** | `Gwenview` | — | 4.581 ms | 84,6 MB | — |
| **83 MB `.RAF` (SD 1.342, preview)** | **`rafaga`** | **418 ms** | **266 ms** | **41,3 MB** | **21× más rápido** (caliente) · **14,6×** (frío) |
| **83 MB `.RAF` (SD 1.342)** | `Gwenview` | 6.116 ms *(100,7 MB SD)* | 5.577 ms | 111,3 MB | — |
| **25 MB `.JPG` (SD 1.342)** | **`rafaga`** | **500 ms** | **464 ms** | **80,2 MB** | **10,8× más rápido** (caliente) · **14,5×** (frío) |
| **25 MB `.JPG` (SD 1.342)** | `Gwenview` | 7.243 ms | 5.002 ms | 111,1 MB | — |

### ¿Por qué es tanta la diferencia?

1. **Demosaicing inteligente vs fuerza bruta:** Gwenview invoca `libraw` en demosaicing completo de 40 MP de múltiples pasadas (~34,5 s de CPU) en cada `.RAF`. `rafaga` muestra primero el preview embebido al instante y revela en paralelo el RAW real en modo rápido (~10 MP, ~99 ms warm) o lineal completo (40 MP, ~428 ms warm).
2. **Aislamiento de `.RAF` al ver `.JPG`:** al abrir un `.JPG` en una carpeta con pares `JPG+RAF`, Gwenview precarga el `.RAF` adyacente (disparando 5 s y 1,4 GB de RAM). `rafaga` solo precarga vecinos `.JPG` y el preview ligero de 5 MB del `.RAF` par.
3. **Motor SIMD + caché acotada en Rust:** `zune-jpeg` decodifica JPEGs de 40 MP en ~150–250 ms y la caché LRU mantiene las texturas en GPU para que alternar con `R` o pasar con `←`/`→` sea instantáneo.

---

## Controles y atajos

Incluye una **leyenda compacta y semitransparente** en el lateral inferior derecho (ocultable con `H` o `×`).

| Control | Acción |
| --- | --- |
| `←` / `→`, `Retroceso` / `Espacio`, `RePág` / `AvPág` | Foto anterior / siguiente |
| `Home` / `End` | Primera / última foto |
| `R` o clic en `[JPG]` / `[RAF]` | Alternar entre `.JPG` y `.RAF` en pares manteniendo zoom y rotación |
| `D` o clic en la insignia RAW | Cambiar modo de `.RAF`: *RAW real (~10 MP)* → *RAW 1:1 (40 MP)* → *Preview Fuji* |
| `M` | Filtrar carpeta: *Agrupados (JPG+RAF)* → *Todos* → *Solo JPG* → *Solo RAF* |
| `[` / `]` (o `,` / `.`) y botones `↺` / `↻` | Rotar vista 90° en GPU (solo visual, sin tocar el archivo) |
| Rueda del ratón / `+` / `-` | Zoom (anclado al cursor) |
| Arrastrar con clic izquierdo | Mover imagen (pan) |
| `0` o `F` | Ajustar a la ventana |
| `1` | Zoom 100% (1:1) |
| `F11` o doble clic | Pantalla completa |
| `I` | Mostrar / ocultar barra EXIF inferior |
| `H` o `?` | Mostrar / ocultar leyenda lateral de atajos |
| `Esc` o `Q` | Salir |

---

## Compilación e instalación en Linux

### Requisitos
- Rust (`cargo` / `rustc`)
- `libraw` (cabeceras y librería `libraw_r`, p. ej. `libraw` en Arch/Fedora o `libraw-dev` en Debian/Ubuntu)
- Librerías estándar de Wayland / X11 + OpenGL

### Compilar e instalar

```bash
cargo build --release
mkdir -p ~/.local/bin ~/.local/share/applications ~/.local/share/icons/hicolor/256x256/apps
ln -sf "$(pwd)/target/release/rafaga" ~/.local/bin/rafaga
cp assets/logo.png ~/.local/share/icons/hicolor/256x256/apps/rafaga.png
```

### Asociar como visor predeterminado (`xdg-mime`)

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
