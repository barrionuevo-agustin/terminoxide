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

El sitio compilado queda en `web/dist/`. Las cifras de latencia p95 proceden de la [validación del hito 2](../ROADMAP.md#validación-del-hito-2).

## Arte del hero

El hero usa [AsciiTerrainWave.astro](src/components/AsciiTerrainWave.astro). La dependencia GSAP ya está declarada en este proyecto. Para usarlo en otro sitio Astro, instala GSAP desde la raíz de ese sitio.

```sh
npm install gsap
```

Ejemplo en `src/pages/index.astro`:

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
