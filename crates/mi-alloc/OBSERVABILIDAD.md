# Opciones y observabilidad de mi-alloc

Con la feature `std`, el primer acceso a `NATIVE_SUBPROC` lee el entorno. Define las variables antes de lanzar el proceso. Una opción establecida con `option_set` antes de ese acceso tiene prioridad. Para un `Subproc` propio, llama a `apply_options_to_subproc` antes de crear los heaps. Los cambios posteriores de muestreo no invalidan las páginas directas ya almacenadas.

| Variable | Efecto |
| --- | --- |
| `MIMALLOC_EAGER_COMMIT=1` | Compromete toda la arena nueva al reservarla. |
| `MIMALLOC_PURGE_DECOMMITS=0` | Usa `reset` y mantiene el compromiso. El contenido puede seguir sucio. El valor predeterminado usa `decommit`. La recolección forzada puede liberar una arena vacía completa. |
| `MIMALLOC_SHOW_STATS=1` | Imprime en stderr al destruir el último heap TLS, si el sistema ejecuta su destructor. |
| `MIMALLOC_SHOW_ERRORS=1` | Informa fallos de asignación de `VzAlloc` y errores de `try_dealloc` con `std`. |
| `MIMALLOC_SECURE=1` | Codifica los enlaces y mezcla cada lote de hasta 64 bloques con las claves de la página. |
| `MIMALLOC_GUARDED_SAMPLE_RATE=N` | Cada solicitud elegible tiene probabilidad aproximada 1/N de recibir una página de guarda. Cero desactiva el muestreo. |
| `MIMALLOC_GUARDED_SAMPLE_SEED=S` | Una semilla distinta de cero reproduce las decisiones en el mismo orden global de solicitudes. Con cero se solicita entropía al SO. |
| `MIMALLOC_PROFILE_SAMPLE_PERIOD=N` | Activa el muestreo por bytes. Cero lo desactiva. |

## Estadísticas

Cada `Theap` acumula bytes normales por clase en contadores locales. `flush_stats()`, `collect()` y la destrucción publican los cambios. Para obtener totales globales consistentes, detén la carga y haz que cada propietario publique antes de leer `Subproc::detailed_stats()`. `tls::global_detailed_stats()` publica solo el hilo que llama antes de leer el total. Una liberación remota puede aparecer antes que su asignación. Los picos agregados dependen del orden de publicación.

`threads` cuenta heaps activos, incluidos varios heaps explícitos del mismo hilo. `malloc_requested` conserva la convención de bytes de bloque normales redondeados. `committed` mide memoria comprometida en arenas y asignaciones dedicadas. El RSS depende también del sistema operativo.

## Perfiles

`tls::global_profile(&mut buffer)` escribe protobuf pprof en el buffer y devuelve la longitud o `None` si falta espacio. Un buffer de 128 KiB cubre los 256 grupos actuales. Cada grupo incluye el bin, tamaño de bloque, identificador del heap y hasta 12 direcciones de retorno. La primera ubicación de cada muestra representa el bin. Las demás contienen direcciones nativas sin simbolizar. Conserva el binario con símbolos y las bases de carga del proceso para analizarlas.

La captura usa `RtlCaptureStackBackTrace` en Windows y `_Unwind_Backtrace` en Linux salvo ARM de 32 bits. Para perfilar en Linux con `panic=abort`, compila con `-C force-unwind-tables=yes`. Miri y los demás destinos conservan la agrupación por bin sin captura nativa.

## Coste

El camino directo actualiza dos contadores locales por operación normal, uno agregado y otro por bin. La aritmética saturada y las comprobaciones de índice añaden instrucciones y ramas. La publicación usa atomics fuera de ese camino. Con muestreo activo se evita llenar la caché directa para que cada solicitud elegible pase por la decisión de muestreo. El profiler usa un bloqueo durante el registro y la exportación.
