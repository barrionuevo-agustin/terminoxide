# Kit de marca de Terminoxide

La **R con pulso** combina la referencia a Rust con una señal clínica. El pulso es un recorte real en el SVG y toma el color de la superficie.

![Vista previa del kit de marca](vista-previa.png)

## Archivos

| Uso | Archivo |
| --- | --- |
| Composición horizontal para fondo claro | [SVG](logo-horizontal.svg) · [PNG de 1600 px](png/logo-horizontal.png) |
| Composición horizontal para fondo oscuro | [SVG](logo-horizontal-oscuro.svg) · [PNG de 1600 px](png/logo-horizontal-oscuro.png) |
| Composición apilada | [SVG claro](logo-apilado.svg) · [SVG oscuro](logo-apilado-oscuro.svg) · [PNG claro](png/logo-apilado.png) · [PNG oscuro](png/logo-apilado-oscuro.png) |
| Composición horizontal a una tinta | [Negro](logo-horizontal-negro.svg) · [Blanco](logo-horizontal-blanco.svg) |
| Símbolo | [Ámbar](simbolo.svg) · [Negro](simbolo-negro.svg) · [Blanco](simbolo-blanco.svg) · [PNG de 512 px](png/simbolo.png) |
| Iconos de navegador y app | [Favicon SVG](icons/favicon.svg) · [ICO de 16, 32 y 48 px](icons/favicon.ico) · [Apple Touch](icons/apple-touch-icon.png) · [Manifiesto web](icons/site.webmanifest) |

## Composición y tamaño

- Usa la versión horizontal en el encabezado del README, barras de navegación y superficies anchas. Ancho mínimo recomendado de **200 px** en pantalla.
- Usa la versión apilada en superficies cuadradas o estrechas. Ancho mínimo recomendado de **144 px** en pantalla.
- Usa el símbolo solo desde **48 px** de ancho. Para **16–32 px**, usa el favicon, que tiene un pulso más grueso y simplificado.
- Reserva un margen libre de al menos **1/8 del ancho de la R** alrededor de la composición. El margen se mide desde el elemento visible más cercano.
- Escala de forma proporcional. Evita sombras y contornos añadidos. Sobre una foto, usa una superficie clara u oscura uniforme que mantenga legible el pulso.

## Color y tipografía

| Color | Claro | Oscuro | Uso |
| --- | --- | --- | --- |
| Fondo | `#F8FAFC` | `#0B1120` | Superficie principal |
| Teal clínico | `#0D9488` | `#14B8A6` | Acento secundario en la interfaz |
| Ámbar Rust | `#EA580C` | `#F97316` | Símbolo y acentos principales |

El nombre usa **Space Grotesk Bold** trazada en los SVG. `Termin` usa grafito en fondos claros y pizarra clara en oscuros. `oxide` conserva el ámbar `#EA580C` en ambos. Para texto de interfaz usa Inter y, para terminal y código, JetBrains Mono.

## Integración web

Ejemplo para un sitio que sirve los archivos de `icons/` desde `/brand/icons/`.

~~~html
<link rel="icon" href="/brand/icons/favicon.ico" sizes="16x16 32x32 48x48">
<link rel="icon" href="/brand/icons/favicon.svg" type="image/svg+xml">
<link rel="apple-touch-icon" href="/brand/icons/apple-touch-icon.png">
<link rel="manifest" href="/brand/icons/site.webmanifest">
~~~
