# Interfaz C de vzalloc

[include/mimalloc.h](include/mimalloc.h) ofrece paridad 1:1 completa con
[mimalloc 2.2.4](https://github.com/microsoft/mimalloc/blob/v2.2.4/include/mimalloc.h)
(`MI_MALLOC_VERSION == 224`): 164 funciones/macros/plantillas (incluidas las
12 macros de conveniencia `mi_*_tp` y los adaptadores STL de C++
`mi_stl_allocator<T>`, `mi_heap_stl_allocator<T>` y
`mi_heap_destroy_stl_allocator<T>`), las 37 opciones de `mi_option_e`
(más `_mi_option_last` y 6 alias heredados), callbacks, subprocesos,
heaps por defecto/respaldo y wrappers POSIX/MSVC/C++.
Usa la cabecera local.

- Las seis variantes globales con sufijo `_aligned_at` alinean la dirección
  más el desplazamiento. Un desplazamiento no múltiplo de la alineación
  requiere una reserva independiente del sistema operativo.
- Libera con `mi_free` las copias de cadenas y el resultado de
  `mi_realpath(path, NULL)`. Con destino propio se requieren 260 bytes en
  Windows y 4096 en Linux. Windows usa `_fullpath` y permite rutas inexistentes.
- `mi_version()` devuelve `224` (paridad con mimalloc 2.2.4).
  `mi_is_in_heap_region` consulta slices registrados. No valida bloques vivos
  y puede omitir direcciones interiores de reservas enormes.
- `mi_reserve_huge_os_pages*` y `mi_reserve_os_memory(..., allow_large=true)`
  invocan las primitivas reales del sistema operativo (`MAP_HUGETLB` en Linux
  y `MEM_LARGE_PAGES` en Windows) y devuelven `ENOMEM` solo si el SO no
  concede páginas grandes.
- `mi_is_redirected()` detecta si `malloc`/`free` globales están enlazados a
  vzalloc (p. ej. al enlazar `overrides/malloc.c`).
- Están definidas las 37 opciones de `mi_option_e` (junto con `_mi_option_last`
  y 6 alias heredados) y toda la familia `mi_option_*` (`is_enabled`, `enable`,
  `disable`, `set_enabled`, `set_enabled_default`, `get`, `get_clamp`,
  `get_size`, `set`, `set_default`, además de `mi_options_print`).
  Solo las políticas conectadas en `apply_options_to_subproc` tienen efecto.
  El backend trata los retardos negativos de purga como cero.
- Callbacks soportados: `mi_register_deferred_free`, `mi_register_output` y
  `mi_register_error`.
- Wrappers POSIX/Unix/MSVC/C++ incluidos: `mi_cfree`, `mi__expand`,
  `mi_malloc_size`, `mi_malloc_good_size`, `mi_malloc_usable_size`,
  `mi_posix_memalign`, `mi_memalign`, `mi_valloc`, `mi_pvalloc`,
  `mi_aligned_alloc`, `mi_reallocarray`, `mi_reallocarr`,
  `mi_aligned_recalloc`, `mi_aligned_offset_recalloc`, `mi_wcsdup`,
  `mi_mbsdup`, `mi_dupenv_s`, `mi_wdupenv_s`, `mi_new*` y
  `mi_heap_alloc_new*`.
- `mi_stats_merge` publica los contadores del hilo actual. `mi_stats_print`
  escribe en stderr. El callback de `mi_stats_print_out` recibe fragmentos
  válidos solo durante la llamada.

## Heaps, subprocesos y arenas

Crea un heap con `mi_heap_new`, `mi_heap_new_in_arena` o `mi_heap_new_ex`.
Consulta o cambia el heap por defecto y el heap de respaldo con
`mi_heap_get_default`, `mi_heap_set_default` y `mi_heap_get_backing`.
Los subprocesos aislados se gestionan con `mi_subproc_main`,
`mi_subproc_new`, `mi_subproc_delete` y `mi_subproc_add_current_thread`.
Usa el mismo hilo para operar sobre el handle. Otro hilo puede liberar
bloques con `mi_free`.
`mi_heap_delete` separa los bloques vivos, que siguen siendo válidos.
`mi_heap_destroy` los libera todos. Sincroniza antes de destruir o visitar.
Durante `mi_heap_visit_blocks` mantén estable el heap. Cada reserva se presenta
como un área de un bloque. El visitante recibe primero NULL y luego el bloque
si se pidió. Devolver false detiene el recorrido.

`mi_manage_os_memory_ex` recibe un rango exclusivo del sistema válido hasta
el fin del proceso. El inicio debe estar alineado a palabra. Para memoria
sin confirmar se requieren extremos alineados a página y se confirma el
rango completo al registrarlo. Hay 63 identificadores disponibles. No se
devuelve la región al sistema al destruir el heap. Una arena exclusiva solo
sirve a heaps vinculados. Las compartidas se prueban antes de la reserva TLS
ordinaria. Una reserva vinculada falla si no cabe en su arena. La búsqueda
usa el primer hueco suficiente. NUMA, páginas grandes y el indicador de
memoria limpia son informativos. Las reservas a cero siempre se limpian.

Las cabeceras de bloques explícitos son intrusivas. Un índice protegido por
mutex registra sus direcciones. La interfaz C consulta indicadores atómicos
para evitar ese mutex cuando el bucket está vacío. El camino TLS de Rust no
usa el índice. No se garantiza progreso lock-free en la interfaz C.

## Estadísticas

`mi_stats_reset` publica el hilo actual y reinicia totales y picos conservando
los valores vivos. Para un corte preciso sincroniza los demás hilos y llama
a `mi_stats_merge` en cada uno antes del reinicio. `mi_process_info` acepta
NULL en cualquier salida. Tiempo y CPU se expresan en ms desde el inicio del
proceso. RSS y pico RSS son datos del SO. El compromiso actual y máximo
corresponden a los contadores internos y excluyen las regiones donadas.
En Linux se requiere /proc. Los datos no disponibles quedan a cero.

## Compilación

Desde la raíz del workspace, con Rust y un compilador C en Linux:

```sh
cargo build -p mi-cabi --release
cc -std=c11 -Icrates/mi-cabi/include crates/mi-cabi/tests/smoke.c -Ltarget/release -lvzalloc -o target/release/smoke
LD_LIBRARY_PATH=target/release target/release/smoke
```

En Windows GNU, enlaza con libvzalloc.dll.a y coloca vzalloc.dll junto
al ejecutable. También se genera libvzalloc.a para enlace estático.

## Cabeceras complementarias (paridad 1:1 con mimalloc)

Además de [include/mimalloc.h](include/mimalloc.h), se incluyen las tres cabeceras estándar:

- [include/mimalloc-override.h](include/mimalloc-override.h): macros de reemplazo para C/POSIX/Windows (`malloc`, `calloc`, `realloc`, `free`, `strdup`, `_aligned_malloc`, `_msize`, etc.).
- [include/mimalloc-new-delete.h](include/mimalloc-new-delete.h): sobrecargas inline de `operator new` / `operator delete` en C++ (incluyendo C++14 sized delete y C++17 `std::align_val_t`).
- [include/mimalloc-stats.h](include/mimalloc-stats.h): estructura `mi_stats_t` y funciones `mi_stats_get` / `mi_stats_get_json`.

## Reemplazo dinámico automático en Windows (`vzalloc.dll`)

Al compilar `mi-cabi` con `--features override` en Windows:

```sh
cargo build -p mi-cabi --release --features override
```

`vzalloc.dll` parchea en `DllMain` (`DLL_PROCESS_ATTACH`) las tablas de importación (IAT PE32+) de todos los módulos cargados hacia `ucrtbase.dll` / `msvcrt.dll` / `api-ms-win-crt-*` (equivalente a `mimalloc-redirect` en Rust puro), redirigiendo `malloc`, `calloc`, `realloc`, `free`, `_msize`, `_expand`, `_recalloc`, `_aligned_*`, `_strdup` y `_wcsdup` sin enlazar `overrides/malloc.c` ni usar `mimalloc-override.h`. Los punteros asignados antes de cargar la DLL se delegan de forma segura al CRT original.

## Reemplazo automático (`LD_PRELOAD`) en Unix (100% Rust puro)

Compila `mi-cabi` con la feature `override` para exportar los símbolos estándar de C/POSIX/GNU (`malloc`, `calloc`, `realloc`, `reallocarray`, `free`, `aligned_alloc`, `posix_memalign`, `memalign`, `valloc`, `pvalloc`, `malloc_usable_size`, `malloc_trim`, `strdup`, `strndup`) y los símbolos de `operator new` / `operator delete` del ABI Itanium de C++ de 64 bits:

```sh
cargo build -p mi-cabi --release --features override
LD_PRELOAD="$PWD/target/release/libvzalloc.so" python3 mi_script.py
```

En modo `override`, las variantes de `operator new` que lanzan excepciones en C++ abortan el proceso en caso de OOM en lugar de lanzar `std::bad_alloc`; las variantes `nothrow` devuelven `NULL`.

Usa siempre la misma instancia de la biblioteca para reservar, consultar,
redimensionar y liberar. La alineación predeterminada es 16 bytes. Las
alineaciones explícitas deben ser potencias de dos. Incluso con la opción
`tight-small-bins`, `mi_good_size(24)` devuelve 32 para mantener esa alineación.
Una petición de cero bytes reserva al menos un byte. Si `mi_realloc(p, 0)`
tiene éxito, devuelve un bloque con el primer byte a cero que debe liberarse
con `mi_free`. Si falla una reserva se devuelve NULL.
Las funciones rezalloc y recalloc presuponen que el bloque original se
reservó con inicialización a cero y conservan hasta su capacidad utilizable.

## Reemplazos globales opcionales

Enlaza una sola vez los objetos que necesites en el ejecutable. Ejemplo
para GCC o MinGW con la biblioteca dinámica disponible en tiempo de ejecución.

```sh
cc -std=c11 -fno-builtin -Icrates/mi-cabi/include -c crates/mi-cabi/overrides/malloc.c -o target/malloc.o
c++ -std=c++17 -fno-builtin -pthread -Icrates/mi-cabi/include crates/mi-cabi/tests/override.cpp crates/mi-cabi/overrides/new.cpp target/malloc.o -Ltarget/release -lvzalloc -o target/release/override
```

El objeto C define malloc, calloc, realloc y free. En Linux incluye
aligned_alloc, posix_memalign y malloc_usable_size. El archivo C++17 define
new y delete escalares, de arrays, alineados, con tamaño y nothrow.
La DLL por sí sola no intercepta símbolos. Evita mezclar reservas de otras
bibliotecas o del CRT con estos reemplazos, especialmente entre DLL de Windows.
