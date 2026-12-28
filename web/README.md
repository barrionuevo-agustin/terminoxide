# Landing de Terminoxide

Sitio estático en Astro. Requiere Node.js 22.12 o posterior, en una versión par. Desde la raíz del repositorio:

```sh
npm --prefix web ci
npm --prefix web run dev
```

Para compilar y revisar la versión de producción:

```sh
npm --prefix web run build
npm --prefix web run preview
```

El sitio compilado queda en `web/dist/`.

La portada `/` está en inglés y `/es/` está en español. Ambas rutas usan [Landing.astro](src/components/Landing.astro) y los textos de [landingCopy.ts](src/data/landingCopy.ts). Al publicar en GitHub Pages, las dos rutas quedan bajo `/terminoxide/`.

## Fuentes del benchmark

Las mediciones del 28 de diciembre de 2026 usaron el índice v7 de `target/replacement-pinned/snapshot/` con 589.568 conceptos. Los informes locales se guardan bajo `target/`.

- `h5/follow-up/h4-pinned/isolated.json` contiene los 21 perfiles de búsqueda y seis perfiles de consulta por código. La página muestra las búsquedas sin filtro y el rango de p95 por transporte para las consultas por código. El pico de memoria de esa corrida consta en el archivo compañero `isolated-process.json`.
- `replacement-pinned/semantic-after-lookup.json` contiene las mediciones de operaciones semánticas y el tamaño en disco del índice.
- `replacement-pinned/measure-lookup-pinning.json` contiene las pruebas de búsqueda por ámbito con cuatro clientes. La página usa el mínimo y el máximo de los p95 de las tres corridas con el binario final (`variant: "after"`) y toma la latencia de REST hasta completar la decodificación.
- `replacement-pinned/rollback-verification.json` registra los reinicios v7 → v6 → v7 y una medición independiente de búsqueda por ámbito con cuatro clientes al restaurar v7.

La [validación del índice v7](../ROADMAP.md#validación-del-índice-v7) reúne las ediciones, la metodología y los resultados de las corridas.

## Arte del hero

El hero usa [AsciiTerrainWave.astro](src/components/AsciiTerrainWave.astro). La dependencia GSAP ya está declarada en este proyecto. Para usarlo en otro sitio Astro, instala GSAP desde la raíz de ese sitio.

```sh
npm install gsap
```

Ejemplo de uso en un componente Astro:

```astro
---
import AsciiTerrainWave from "../components/AsciiTerrainWave.astro";
---

<AsciiTerrainWave width="100vw" height="clamp(20rem, 40vw, 42rem)" />
```

`height` acepta una longitud CSS o un número de píxeles. La animación respeta la preferencia del sistema para reducir el movimiento.

El [respaldo estático](src/assets/atlas-terminos.webp) es una captura del Canvas con movimiento reducido y se muestra cuando JavaScript está deshabilitado. Astro genera versiones WebP adaptadas al ancho de pantalla. El [atlas original](src/assets/atlas.png) es la referencia visual generada con ImageGen a partir de la maqueta aprobada.

<details>
<summary>Prompt de ImageGen</summary>

```text
Use case: precise-object-edit
Asset type: standalone full-bleed wide hero artwork for the approved Terminoxide Astro landing page.
Input image 1 is the approved design and EDIT TARGET. Extract/recreate JUST its computational typographic terrain, the artwork visible around the bottom half of the black hero, as its own ultra-wide panoramic image. Absolutely remove and exclude the header, wordmark, main headline, tagline, CTA, labels Consulta and Concepto, code SYN-1, all footer and lower page sections. These will be live HTML. Preserve the existing visual language and composition of the actual art, very close to the provided image: a soft-ivory field of miniature silver-gray glyphs, dots and punctuations coalescing into an undulating asymmetrical mountain topographic relief as it sweeps across the image from the lower left toward high right. At around 77 percent of width, a fine jagged burnt-orange vertical contour separates the turbulent glyph terrain from orderly perfectly horizontal dotted traces that continue to the right edge. Some of those organized lines are teal #14B8A6, others remain silver. A very dark plain near-black (#0B0B0B) background. No additional lighting effects. No hardware, no stars, no beams, no waves of neon, no illustrations beyond typographic artwork. There must be no legible words, callouts, labels, or large codes anywhere. The terrain grows from a very low contour on the left to a high crest late on the right, and meets the left and lower edge so it can fill the lower edge of the live hero. Keep the top 12 percent pure black for blending; crisp and high contrast. Treat this as a surgical reconstruction of only the image layer from the reference, not a new composition. Very wide and low, about 2.8:1.
```

</details>
