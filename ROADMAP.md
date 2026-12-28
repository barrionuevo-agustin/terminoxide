# Hoja de ruta de Terminoxide

Terminoxide busca convertir releases de terminologías clínicas aportados por el operador en un índice inmutable y consultarlo desde REST y gRPC. El repositorio mantiene la licencia Apache 2.0 y el modelo BYOD.

## Estado actual

| Área | Estado |
| --- | --- |
| Marca y documentación | Identidad oficial, kit, README y NOTICE disponibles. |
| Workspace | Seis crates, modelo `Concept` / `Designation` / `CodeSystem` y dependencias compartidas. |
| CLI | `build` admite LOINC, SNOMED CT RF2 Snapshot, CIE-10 y CIE-11 MMS. `--base-index` incorpora una clasificación CIE a un nuevo índice combinado. `reindex` actualiza el formato y permite cargar datos semánticos RF2, ámbitos, ValueSets y ConceptMaps. `serve` habilita ambos listeners y permite desactivar uno mediante flags. |
| Ingestión e índice | LOINC admite CSV, ZIP oficial y ediciones descomprimidas. SNOMED CT requiere una edición completa RF2 Snapshot, en ZIP o descomprimida. CIE-10 y CIE-11 MMS requieren un CodeSystem FHIR R4 JSON completo y versionado. El motor lee los formatos de índice v1 a v7 y escribe v7. |
| Búsqueda y API | REST y gRPC comparten el motor, la selección de idioma, la consulta por código con versión opcional y la búsqueda por término con filtro por sistema. Ambos transportes ofrecen búsqueda paginada por ámbito, validación, mapeos por ConceptMap, estado e historial SNOMED CT, detalle de medicamentos argentinos y clasificación a CIE-10. |
| Reproducibilidad | `benchmarks/build_snapshot.py` verifica los checksums y las versiones de las fuentes indicadas en una receta local. Publica el índice en un directorio nuevo con un manifiesto de procedencia. |

## Objetivos del proyecto

1. **Ingestión BYOD.** Importar por streaming LOINC CSV, SNOMED CT RF2, ICD-10 e ICD-11 desde archivos locales. Registrar la procedencia y la versión de cada release. Usar fixtures sintéticos en CI y releases autorizados en validaciones locales.
2. **Índice inmutable.** Ejecutar `build` para escribir y validar el índice antes de publicarlo. `serve` lo abre en solo lectura mediante `mmap`; la memoria residente se mide con el proceso bajo carga.
3. **Búsqueda tolerante a errores.** Resolver códigos exactos, priorizar términos exactos y prefijos, y aplicar Damerau–Levenshtein como etapa posterior. La indexación y la consulta comparten normalización de mayúsculas y diacríticos. La respuesta conserva el texto original.
4. **REST y gRPC simultáneos.** Servir el mismo comportamiento de búsqueda y lookup desde ambos protocolos, sobre una sola instancia `Arc<TerminologyEngine>`, con flags por listener y sin locks de aplicación en la ruta de lectura.
5. **Rendimiento verificable.** Lograr latencia submilisegundo y menos de **150 MB** de memoria residente. Publicar las condiciones de la medición junto con los resultados.

## Hitos en orden de implementación

| Hito | Entregable | Criterio de aceptación |
| --- | --- | --- |
| 1. LOINC de punta a punta | Parser CSV en streaming, escritor de índice persistente, motor de solo lectura y `terminoxide build --source loinc`. | Un test de integración ejecuta la CLI con un CSV sintético, vuelve a abrir el índice desde disco y obtiene el mismo concepto por código y término exacto. Los errores de entrada fallan con diagnóstico y una ejecución fallida preserva cualquier índice válido previo. |
| 2. Ranking y tolerancia a errores | Lookup exacto por sistema y código, búsqueda de términos con exacto y prefijo, normalización, fuzzy por longitud y orden estable. | El corpus de pruebas cubre exactos, prefijos, acentos, transposiciones, tolerancia de dos ediciones, consultas sin resultado y empates reproducibles. Exactos y prefijos se mantienen por delante de los resultados fuzzy. |
| 3. REST y gRPC | Implementar `Search` y `Lookup` en Axum y Tonic. `serve` abre una sola vez el índice y respeta los flags de red actuales. | Una prueba arranca ambos listeners sobre el mismo índice y verifica igualdad de resultados y semántica equivalente de errores. REST solo, gRPC solo y ambos protocolos funcionan; también se comprueba el cierre ordenado. |
| 4. SNOMED CT, ICD-10 e ICD-11 | Agregar RF2 Snapshot, luego una edición explícita de ICD-10 y un paquete versionado de ICD-11. Extender `build` para combinar fuentes en un índice. | Cada parser tiene una prueba sintética y un proceso de validación contra un release BYOD autorizado. Un índice combinado resuelve código + sistema, filtra por sistema y conserva la procedencia de cada release. |
| 5. Benchmark y primera release | Medir el flujo completo, perfilar CPU y RSS y ajustar ranking e índice con los resultados. Publicar instrucciones reproducibles de build y serve. | Se registran corpus, hardware, concurrencia, versión del binario y perfiles de consulta. La release declara los objetivos de rendimiento alcanzados con sus mediciones. |

### Decisiones propuestas

- **LOINC primero.** El CSV y el flag existente permiten probar ingestión, persistencia y consulta en una misma entrega. SNOMED CT e ICD entran después de estabilizar ese contrato.
- **Tantivy como primer backend.** Usar un índice de texto y apertura por `mmap` para obtener una línea base. Evaluar FST y una tabla separada de metadatos si la medición de búsqueda, lookup o RSS justifica esa complejidad.
- **Tolerancia por token normalizado.** Exacto y prefijo para tokens de hasta 3 caracteres, hasta 1 edición para 4–6 y hasta 2 desde 7. Una transposición adyacente cuenta como una edición. `dabetes` tiene 7 caracteres y encuentra `diabetes` con una sola edición dentro de su margen de dos.
- **Contrato de persistencia.** Registrar versión del formato, versiones de los releases y conteos en un manifiesto del índice. Construir en una ubicación temporal y validar antes de publicar, con pruebas de reapertura y fallos de build.

## Cómo medir el éxito

La propuesta inicial es usar el **p95** para interpretar el objetivo de latencia. Medir por separado el motor dentro del proceso y REST y gRPC de extremo a extremo en loopback, con ambos listeners activos. La meta es **p95 < 1 ms** por transporte en la carga de referencia caliente y **RSS pico < 150 MB** durante esa carga. Reportar p50, p99, throughput, arranque en frío, tamaño del índice y costo de construirlo por separado.

Fijar un corpus reproducible con búsquedas exactas, por prefijo y fuzzy, además de lookups y consultas sin resultado. Documentar release y cantidad de conceptos por fuente, hardware, sistema operativo, límites de resultados, concurrencia y calentamiento. La línea base inicial puede usar LOINC. La medición final debe incluir el índice combinado y los releases completos autorizados que se declaren compatibles.

## Validación del hito 1

El ZIP local `Loinc_2.83.zip` produjo un índice con **112.405 conceptos** en `target/loinc-2.83-index`. El conteo coincidió con las filas de la tabla principal. En un proceso nuevo se verificaron cinco lookups por código y cinco búsquedas por término exacto sobre el índice reabierto.

Pasaron las pruebas del workspace, incluidas las tres pruebas de integración que cubren CSV, ZIP y preservación de un índice previo tras un build fallido. LOINC 2.83 es la versión provisional del corpus comparativo con Snowstorm.

## Validación del hito 2

El índice de LOINC 2.83 se reindexó en formato 2 a partir de los **112.405 conceptos** del formato 1. Pasaron cinco pruebas de integración. El orden se mantuvo al invertir la ingestión sintética, reabrir el índice y repetir 15 consultas sobre el corpus real. El formato 1 sigue disponible para lookup y búsqueda exacta.

Medición local del motor en Windows, CPU AMD Ryzen AI Max+ 392, compilación `release`. Una consulta en vuelo, cinco entradas distintas por grupo, 100 consultas de calentamiento y 1.000 mediciones por grupo. Las búsquedas pidieron hasta diez resultados.

| Grupo | p50 (ms) | p95 (ms) | p99 (ms) |
| --- | ---: | ---: | ---: |
| Lookup por código | 0,0025 | 0,0027 | 0,0028 |
| Sólo exactos | 0,0107 | 0,0127 | 0,0163 |
| Cascada con entrada exacta | 1,6760 | 3,5386 | 3,7678 |
| Cascada con prefijo | 0,3288 | 1,0644 | 1,2694 |
| Cascada con error | 0,6489 | 0,7955 | 1,1455 |

| Footprint | Formato 1 | Formato 2 |
| --- | ---: | ---: |
| Índice en disco | 12,3 MB | 15,0 MB |
| Memoria residente en caliente | 6,4 MB | 12,4 MB |
| Pico de memoria residente al consultar | 6,4 MB | 13,3 MB |

El p95 de la cascada con entrada exacta fue mayor que el de la búsqueda sólo exacta. La cascada consulta las etapas siguientes cuando hay menos resultados que el límite solicitado. Estas métricas corresponden al motor local con LOINC.

## Validación del hito 3

REST y gRPC compartieron un índice bilingüe de LOINC 2.83 con **112.405 conceptos**. Las 44 solicitudes de paridad devolvieron los mismos códigos, textos, designaciones, idiomas y orden, incluido un resultado vacío. Las pruebas sintéticas cubrieron los modos con uno o dos listeners y la equivalencia de errores. Una instancia aislada cerró ambos listeners con Ctrl+C y código de salida 0.

El release aportó al menos una variante oficial en español para **93.037 conceptos (82,8 %)**. En los otros **19.368** se usa el término inglés. `es-419` prioriza México, Argentina y España, en ese orden. `display_language` expone el idioma del término devuelto.

Medición de punta a punta en Windows sobre un AMD Ryzen AI Max+ 392, con binarios `release` y los dos listeners activos en loopback. Se reutilizó una conexión por protocolo con una solicitud en vuelo, cinco entradas por grupo, 100 solicitudes de calentamiento y 1.000 mediciones por grupo y por transporte. Las búsquedas pidieron hasta diez resultados. Las latencias incluyen el envío y la decodificación de la respuesta en el cliente.

| Idioma | Consulta | REST p50 / p95 / p99 (ms) | gRPC p50 / p95 / p99 (ms) |
| --- | --- | ---: | ---: |
| Inglés | Lookup por código | 0,028 / 0,081 / 0,134 | 0,043 / 0,130 / 0,218 |
| Inglés | Búsqueda con término exacto | 1,429 / 2,574 / 3,025 | 1,447 / 2,657 / 3,062 |
| Inglés | Búsqueda con prefijo | 0,763 / 2,445 / 2,867 | 0,789 / 2,460 / 2,920 |
| Inglés | Búsqueda con error | 0,893 / 1,388 / 1,704 | 0,921 / 1,403 / 1,671 |
| Español LATAM | Lookup por código | 0,028 / 0,078 / 0,147 | 0,043 / 0,121 / 0,210 |
| Español LATAM | Búsqueda con término exacto | 5,428 / 7,056 / 7,736 | 5,548 / 7,180 / 7,815 |
| Español LATAM | Búsqueda con prefijo | 0,757 / 2,361 / 2,961 | 0,794 / 2,472 / 2,971 |
| Español LATAM | Búsqueda con error | 0,904 / 1,350 / 1,553 | 0,938 / 1,448 / 1,762 |

| Footprint | Medición |
| --- | ---: |
| Índice bilingüe en disco | 28,65 MB |
| Memoria residente al inicio | 7,75 MB |
| Memoria residente al terminar la carga | 17,73 MB |
| Pico de memoria residente de ambos listeners | 21,92 MB |

El lookup cumple el objetivo de p95 menor a 1 ms y el proceso cumple el límite de 150 MB. Los seis grupos de búsqueda por texto superan 1 ms en p95.

### Optimización de la búsqueda exacta en español

Las cinco etiquetas españolas del corpus exacto dejaron lugares libres después de los exactos y prefijos. El perfil ubicó el costo principal en completar esos lugares con la etapa tolerante a errores. Cada consulta tenía entre ocho y diez tokens distintos. El motor recorría el diccionario de términos para cada token y repetía la expansión para puntuar las distancias de uno y dos en los tokens largos.

En consultas con ocho o más tokens distintos, la etapa tolerante a errores usa primero los tokens obligatorios más selectivos para acotar los candidatos. Luego verifica los candidatos con la misma distancia y los ordena con el mismo desempate por código. Si el conjunto supera 512 candidatos, se usa la consulta completa. La comparación entre binarios confirmó respuestas completas idénticas en **1.722 búsquedas** y **148 lookups**, con inglés, español LATAM, argentino y de España.

La comparación usó el mismo índice bilingüe de LOINC 2.83, con 1.000 solicitudes por grupo y transporte después del calentamiento. Ambos listeners estuvieron activos en cada proceso de medición.

| Métrica | Antes | Después |
| --- | ---: | ---: |
| Exacta en español, REST p95 | 6,796 ms | 5,172 ms |
| Exacta en español, gRPC p95 | 8,264 ms | 5,220 ms |
| Exacta en inglés, REST p95 | 2,534 ms | 2,514 ms |
| Exacta en inglés, gRPC p95 | 2,733 ms | 2,683 ms |
| Memoria residente al terminar la carga | 18,05 MB | 21,65 MB |
| Pico de memoria residente de ambos listeners | 21,82 MB | 23,27 MB |
| Índice bilingüe en disco | 28,65 MB | 28,65 MB |

## Validación de SNOMED CT RF2 en el hito 4

Snowstorm publicó **SNOMEDCT-AR 2025-11-20**, sobre la edición en español **2025-11-10**. La edición completa disponible para este benchmark fue **Argentina 2025-08-20**. Su Snapshot incluye la base internacional **2025-07-01** y la traducción en español **2025-05-10**. La medición es provisional hasta disponer del RF2 argentino de noviembre.

El índice combinado contiene **540.329 conceptos**, de los cuales **427.924** son SNOMED CT activos y **112.405** son LOINC 2.83. `es-419` prioriza las descripciones preferidas del módulo argentino, luego las preferidas del refset de idioma español y finalmente usa el inglés cuando falta el español. `display_language` indica el idioma seleccionado.

REST y gRPC coincidieron en 111 solicitudes de verificación, con filtros por sistema, consultas sin filtro y ambos idiomas. Pasaron nueve pruebas de integración del workspace. La medición usó binarios `release` en Windows, un AMD Ryzen AI Max+ 392, conexiones persistentes por loopback, una solicitud en vuelo y hasta diez resultados. Hubo 100 solicitudes de calentamiento y 1.000 solicitudes medidas por grupo y transporte.

| Sistema e idioma | Consulta | REST p95 (ms) | gRPC p95 (ms) |
| --- | --- | ---: | ---: |
| SNOMED CT, español LATAM | Lookup | 0,154 | 0,249 |
| SNOMED CT, español LATAM | Término exacto | 0,849 | 0,966 |
| SNOMED CT, español LATAM | Prefijo | 1,351 | 1,448 |
| SNOMED CT, español LATAM | Error tipográfico | 3,205 | 3,396 |
| SNOMED CT, inglés | Lookup | 0,101 | 0,155 |
| SNOMED CT, inglés | Término exacto | 9,490 | 9,440 |
| LOINC, español LATAM | Lookup | 0,160 | 0,256 |
| LOINC, español LATAM | Término exacto | 15,150 | 15,040 |
| Ambos sistemas, español LATAM | Término exacto | 9,416 | 9,657 |
| Ambos sistemas, español LATAM | Prefijo | 5,746 | 5,846 |
| Ambos sistemas, español LATAM | Error tipográfico | 3,491 | 3,584 |

El índice ocupa **123,18 MB en disco** y se construyó en **20,15 s**. La memoria residente del proceso compartido pasó de **7,93 MB al inicio** a **31,09 MB al final** y alcanzó un pico de **33,09 MB**. El proceso cumple el límite de 150 MB. Los tres grupos de búsqueda sin filtro superan la meta de p95 menor a 1 ms.

## Validación de CIE-10 en el hito 4

Se incorporó la versión `2016-who-tabular-es-deis-2026-08` de Snowstorm. La expansión FHIR fijó esa versión y el idioma español. Se unieron los primeros 10.000 resultados con una expansión que los excluía y se comprobó el total de **12.187 códigos únicos**. El archivo local registra la versión y se verificó con SHA-256 antes de la ingestión.

El nuevo índice conserva los **427.924 conceptos** del Snapshot argentino de SNOMED CT **2025-08-20** y los **112.405 conceptos** de LOINC **2.83**, para un total de **552.516 conceptos**. Pasaron 11 pruebas de integración y se verificaron 147 respuestas equivalentes en REST y gRPC.

Se midió de punta a punta en Windows con ambos servicios activos, conexiones persistentes por loopback, una solicitud en vuelo y hasta diez resultados por búsqueda. Cada grupo y transporte tuvo 100 solicitudes de calentamiento y 1.000 solicitudes medidas. Los grupos sin filtro incluyen consultas de los tres sistemas.

| Sistema e idioma | Consulta | REST p95 (ms) | gRPC p95 (ms) |
| --- | --- | ---: | ---: |
| CIE-10, español LATAM | Lookup | 0,095 | 0,138 |
| CIE-10, español LATAM | Término exacto | 1,030 | 1,122 |
| CIE-10, español LATAM | Prefijo | 5,241 | 5,503 |
| CIE-10, español LATAM | Error tipográfico | 1,694 | 1,793 |
| Tres sistemas, español LATAM | Término exacto | 4,941 | 4,897 |
| Tres sistemas, español LATAM | Prefijo | 4,957 | 4,969 |
| Tres sistemas, español LATAM | Error tipográfico | 2,556 | 2,692 |

El índice ocupa **124,36 MB en disco**, 1,18 MB más que el índice local de dos sistemas. La memoria residente del proceso compartido fue de **7,98 MB al inicio**, **32,94 MB al final** y **35,28 MB de pico**. La construcción a partir del índice local y la exportación CIE-10 tomó **15,92 s** y alcanzó **237,00 MB** de memoria residente pico.

## Validación de CIE-11 MMS en el hito 4

Se incorporó **CIE-11 MMS 2026-01 en español**, publicada en Snowstorm como `icd11-mms-2026-01-es`. Cuatro expansiones FHIR con versión e idioma fijos recuperaron **37.052 códigos únicos**. Se comprobó el total de la edición y se verificó la exportación con SHA-256 antes de la ingestión.

El índice contiene **589.568 conceptos** y conserva los 427.924 de SNOMED CT Argentina 2025-08-20, los 112.405 de LOINC 2.83 y los 12.187 de CIE-10 en español. Pasaron 12 pruebas de integración. REST y gRPC coincidieron en 183 solicitudes, incluida la resolución de un código de extensión MMS con su título en español.

Se midió de punta a punta con ambos servicios activos, conexiones persistentes por loopback, una solicitud en vuelo y hasta diez resultados por búsqueda. Cada grupo y transporte tuvo 100 solicitudes de calentamiento y 1.000 solicitudes medidas. Los grupos sin filtro incluyen consultas de los cuatro sistemas.

| Sistema e idioma | Consulta | REST p95 (ms) | gRPC p95 (ms) |
| --- | --- | ---: | ---: |
| CIE-11 MMS, español LATAM | Lookup | 0,125 | 0,187 |
| CIE-11 MMS, español LATAM | Término exacto | 3,841 | 3,905 |
| CIE-11 MMS, español LATAM | Prefijo | 5,357 | 5,576 |
| CIE-11 MMS, español LATAM | Error tipográfico | 2,175 | 2,162 |
| Cuatro sistemas, español LATAM | Término exacto | 4,543 | 4,739 |
| Cuatro sistemas, español LATAM | Prefijo | 4,958 | 5,005 |
| Cuatro sistemas, español LATAM | Error tipográfico | 2,326 | 2,361 |

El índice ocupa **127,86 MB en disco**, 3,50 MB más que el índice de tres sistemas. La memoria residente del proceso compartido fue de **7,95 MB al inicio**, **35,27 MB al final** y **37,60 MB de pico**. La construcción a partir del índice local y la exportación CIE-11 tomó **14,33 s** y alcanzó **242,91 MB** de memoria residente pico.

## Hito 5 · Comparación con Snowstorm y optimización

### Comparación con Snowstorm de producción

Se usaron las mismas ediciones de CIE-10 en español, `2016-who-tabular-es-deis-2026-08`, y CIE-11 MMS en español, `2026-01`. Para SNOMED CT Argentina se comparó la edición local 2025-08-20 con la edición 2025-11-20 de producción. Para LOINC se usó la edición local 2.83 y el CodeSystem disponible en Snowstorm, que no declara versión.

Se midió desde el mismo cliente Windows con conexiones persistentes y una solicitud en vuelo. Terminoxide se consultó por REST en loopback y Snowstorm por FHIR a través de la red, con un máximo de cinco solicitudes por segundo en producción. Las búsquedas pidieron hasta diez resultados. Se tomaron 100 mediciones por perfil para cada CIE y 60 por perfil para SNOMED CT y LOINC. La latencia incluye red y decodificación de la respuesta. El filtro FHIR y la búsqueda de Terminoxide aplican reglas de coincidencia propias. [Servicio de terminología FHIR R4](https://hl7.org/fhir/R4/terminology-service.html).

Cada celda de latencia muestra **Terminoxide REST / Snowstorm FHIR**, en ms de p95. Las cifras corresponden a la corrida comparativa inicial.

| Sistema | Código | Etiqueta exacta | Prefijo | Error tipográfico | Respuestas con resultados ante errores |
| --- | ---: | ---: | ---: | ---: | ---: |
| CIE-10, edición coincidente | 0,681 / 299,932 | 2,718 / 263,312 | 6,307 / 278,581 | 3,822 / 256,789 | 100/100 · 0/100 |
| CIE-11 MMS, edición coincidente | 0,574 / 262,032 | 6,239 / 303,902 | 6,713 / 272,346 | 4,253 / 259,409 | 100/100 · 20/100 |
| SNOMED CT Argentina, ediciones de 2025 | 0,673 / 946,442 | 1,825 / 977,552 | 2,660 / 1037,216 | 5,783 / 824,703 | 60/60 · 12/60 |
| LOINC 2.83 local, versión de producción sin confirmar | 0,653 / 496,824 | 11,304 / 261,322 | 6,667 / 254,456 | 5,617 / 257,053 | 60/60 · 0/60 |

### Footprint de producción

| Métrica | Terminoxide local v3 | Terminoxide local v4 | Snowstorm + Elasticsearch en producción |
| --- | ---: | ---: | ---: |
| Pico de memoria residente observado | 37,40 MB | 31,60 MB | 5,23 GB |
| Índices en disco | 127,86 MB | 145,69 MB | 4,76 GB |
| Volumen de datos, logs y directorios de las asignaciones | | | 4,78 GB |

En producción, el máximo de la suma del RSS de las tres JVM fue de **5.227.339.776 bytes** en diez muestras emparejadas, una por segundo, bajo tráfico normal. Los picos que Linux reportó para los procesos en ejecución fueron **2,46 GB** para Snowstorm, **2,64 GB** para el servidor de Elasticsearch y **120,55 MB** para su JVM auxiliar. El benchmark local midió el pico del proceso de Terminoxide con REST y gRPC activos. La carga, la plataforma y parte de las ediciones difieren entre ambos entornos. [API de asignaciones de Nomad](https://developer.hashicorp.com/nomad/api-docs/allocations).

Elasticsearch reportó **4.756.907.974 bytes** de índices en 27 shards y **1.485 bytes** de translog. Los índices ocupan **37,2 veces** el tamaño del índice local. El uso medido de **4.781.768.704 bytes** corresponde a los bloques asignados al volumen de Elasticsearch y a los logs y directorios de ambas asignaciones, con el translog ya incluido en el volumen. [Estadísticas de índices de Elasticsearch](https://www.elastic.co/docs/api/elasticsearch/operation/operation-indices-stats).

### Optimización y verificación del ranking

La búsqueda resuelve los prefijos con una coincidencia literal en el diccionario y deduplica por documento los resultados de fases anteriores. Para los tokens tolerantes a errores, una sola expansión calcula el puntaje de la mejor coincidencia de cada documento, con transposiciones y desempate por código. Las fases de distancia cero y uno permiten terminar la búsqueda al alcanzar el límite pedido.

Sobre el mismo índice, los binarios de referencia y optimizado devolvieron los mismos códigos, textos, idiomas, designaciones y orden para **2.448 búsquedas** y **61 lookups**. Pasaron 13 pruebas de integración.

En la medición local pareada se alternaron ambos binarios para cada entrada, con una solicitud en vuelo, conexiones persistentes, 100 solicitudes de calentamiento y 1.000 mediciones por perfil, protocolo y binario. Los siguientes perfiles consultan los cuatro sistemas sin filtro en español LATAM.

| Entrada | REST p95 antes → después (ms) | gRPC p95 antes → después (ms) |
| --- | ---: | ---: |
| Término exacto | 6,060 → 5,804 | 6,149 → 5,777 |
| Prefijo | 5,363 → 5,421 | 5,497 → 5,524 |
| Error tipográfico | 4,210 → 1,275 | 4,353 → 1,512 |

Con el filtro CIE-10, las consultas con error tipográfico alcanzaron **0,793 ms en REST** y **0,876 ms en gRPC**. En esa corrida, los perfiles sin filtro todavía superaban 1 ms. En corridas aisladas, con ambos listeners activos, el pico de memoria residente pasó de **36,98 MB** a **37,40 MB**. Ambos binarios abrieron el mismo índice de **127,86 MB**.

### Seguimiento del rendimiento

El formato 4 consolida el índice y agrega postings para prefijos normalizados de hasta ocho caracteres. El motor usa candidatos selectivos para etiquetas largas y reutiliza expansiones difusas y autómatas en cachés acotadas por índice. El orden sigue siendo coincidencia exacta, prefijo y distancia de edición, con desempate por código. Una búsqueda que recibe una etiqueta exacta puede recorrer las etapas siguientes para completar el límite solicitado.

El servidor sigue abriendo los formatos anteriores. Para generar la copia optimizada a partir de un índice local existente, usá un directorio de salida nuevo.

```powershell
terminoxide reindex --from-index ./index-v3 --index ./index-v4
```

La corrida pareada alternó el binario de referencia con índice v3 y el optimizado con índice v4 sobre los mismos **589.568 conceptos**. Se usaron conexiones persistentes en loopback, ambos listeners activos, una solicitud en vuelo, 100 solicitudes de calentamiento y 1.000 mediciones por perfil, protocolo y binario. Todos los valores de la tabla son p95 en ms.

| Perfil | REST pareada, v3 → v4 | gRPC pareada, v3 → v4 | REST aislada, v4 | gRPC aislada, v4 |
| --- | ---: | ---: | ---: | ---: |
| Etiqueta exacta sin filtro, es-419 | 10,554 → 1,072 | 10,561 → 1,214 | 0,852 | 0,915 |
| Prefijo sin filtro, es-419 | 12,226 → 0,642 | 12,379 → 0,753 | 0,483 | 0,569 |
| Error tipográfico sin filtro, es-419 | 1,395 → 0,617 | 1,469 → 0,696 | 0,508 | 0,579 |
| Etiqueta exacta LOINC, es-419 | 11,284 → 1,100 | 11,223 → 1,276 | 0,714 | 0,792 |
| Etiqueta exacta LOINC, en | 8,534 → 0,896 | 8,750 → 1,034 | 0,686 | 0,737 |
| Etiqueta exacta CIE-10, es-419 | 2,073 → 1,054 | 2,184 → 1,134 | 0,798 | 0,870 |

En la corrida pareada, **17 de 21 perfiles de búsqueda** quedaron por debajo de 1 ms en ambos transportes. Los cuatro perfiles por encima de la meta fueron las tres búsquedas exactas con filtro que figuran en la tabla y la exacta sin filtro. En la corrida aislada, los **21 perfiles** quedaron por debajo de 1 ms y el proceso compartido alcanzó **31,60 MB** de memoria residente pico. El índice v4 agregó **17,83 MB** en disco y redujo **5,80 MB** de memoria residente pico frente a la medición aislada anterior.

Se mantuvieron el orden y el contenido de **3.060 búsquedas** y **61 consultas por código**, con límites de hasta 100 resultados. Se comprobó paridad REST/gRPC en **183 solicitudes** del benchmark y pasaron las **14 pruebas de integración** y `cargo check --workspace`.

## Validación del índice v7

El 28 de diciembre de 2026 se midió un índice de **589.568 conceptos** creado a partir de una receta con versiones y checksums fijados. El índice incluía tablas semánticas SNOMED CT y siete ámbitos materializados.

| Sistema | Edición | Conceptos |
| --- | --- | ---: |
| SNOMED CT Argentina | 2025-08-20 | 427.924 |
| LOINC | 2.83 | 112.405 |
| CIE-10 en español | `2016-who-tabular-es-deis-2026-08` | 12.187 |
| CIE-11 MMS en español | 2026-01 | 37.052 |

### Búsqueda y consulta por código

Se usó un binario `release` en Windows, con ambos servicios activos, conexiones persistentes por loopback, una solicitud en vuelo y hasta diez resultados por búsqueda. Se hicieron 100 consultas de calentamiento y 1.000 mediciones por perfil y transporte. Cada perfil de búsqueda sin filtro usó 20 entradas distintas.

| Consulta sin filtro, español LATAM | REST p95 (ms) | gRPC p95 (ms) |
| --- | ---: | ---: |
| Término exacto | 0,4666 | 0,5028 |
| Prefijo | 0,2700 | 0,3359 |
| Término con errata | 0,3068 | 0,3885 |

Los **21 perfiles de búsqueda** quedaron por debajo de **1 ms de p95** en ambos transportes. Los seis perfiles de consulta por código tuvieron un p95 de **0,0871 a 0,1249 ms en REST** y **0,1375 a 0,1895 ms en gRPC**. El proceso compartido alcanzó **31,97 MB de memoria residente pico** y el índice ocupó **298,17 MB en disco**.

### Operaciones semánticas y concurrencia

En una corrida independiente con el mismo índice, los diez perfiles semánticos tuvieron p95 entre **0,2091 y 0,8433 ms en REST** y entre **0,1859 y 0,6826 ms en gRPC**. Se midieron búsqueda por ámbito, validación, detalle de medicamentos y envases multicomponente, estado de conceptos inactivos y clasificación a CIE-10. Cada operación y transporte tuvo 100 solicitudes de calentamiento y 1.000 mediciones secuenciales.

En tres corridas con cuatro clientes concurrentes por transporte, se midieron 2.000 solicitudes por consulta y corrida sobre el ámbito de condiciones en español de Argentina. Los rangos muestran el mínimo y el máximo de los tres p95. En REST la medición incluye la decodificación.

| Búsqueda por ámbito | REST p95 (ms) | gRPC p95 (ms) |
| --- | ---: | ---: |
| Término exacto | 0,7324–0,9074 | 0,8809–0,9506 |
| Término con errata | 0,6218–0,7754 | 0,7355–0,8371 |

### Restauración del índice

Se reinició el servidor con el índice v7, se volvió a v6 y se restauró v7. Cada etapa reutilizó las mismas direcciones de escucha y dejó intactos los archivos de los índices. Se verificaron 13 casos REST y seis casos gRPC deterministas en las tres etapas. Al restaurar v7 también coincidieron los diez casos semánticos de gRPC de la primera etapa.

El tiempo desde el inicio del proceso hasta la primera respuesta REST fue de **171,84 ms** para v7, **146,78 ms** para v6 y **166,48 ms** al restaurar v7. La prueba independiente con cuatro clientes tras restaurar v7 registró **1,0762 ms REST y 0,7403 ms gRPC** de p95 para el término exacto por ámbito, y **0,9387 ms REST y 0,6538 ms gRPC** para el término con errata.

Los [informes locales de referencia](web/README.md#fuentes-del-benchmark) incluyen las mediciones de búsqueda, semántica, concurrencia y restauración.
