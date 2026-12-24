# Sandhopper — brand asset kit

Sandhopper is a WatchFor-integrated monitoring agent for sandbox environments. It detects failures, stuck executions and performance issues. The grasshopper mark incorporates a telemetry-like zigzag.

## Recommended assets

| Use | File |
|---|---|
| Website, docs, light UI | `logos/sandhopper-logo-horizontal-primary.svg` |
| Dark UI | `logos/sandhopper-logo-horizontal-dark-background.svg` |
| GitHub README | both horizontal logos in a `<picture>`, as in this repository's README: the primary one disappears on GitHub's dark theme |
| Raster banner on a light background | `logos/sandhopper-logo-horizontal-primary.png` |
| Link preview (GitHub, chat, social) | `social/sandhopper-social-1280x640.png` |
| Standalone icon, natural proportions | `icons/sandhopper-icon-mark-teal.svg` |
| App, sidebar, dashboard icon | `icons/sandhopper-icon-square-teal.svg` |
| Avatar / app tile | `icons/sandhopper-icon-badge-dark-512x512.png` |
| Modern browser favicon | `favicons/sandhopper-favicon.svg` |
| Legacy browser favicon | `favicons/sandhopper-favicon.ico` |
| Apple touch icon | `favicons/sandhopper-favicon-180x180.png` |
| PWA icon | `favicons/sandhopper-favicon-192x192.png`, `favicons/sandhopper-favicon-512x512.png` |

## Brand tokens

- Product: Sandhopper
- Logo spelling: **sandhopper** (lowercase)
- Accent teal: **#00B79C**
- Ink navy: **#0B1429**
- White: **#FFFFFF**
- Teal for text on white: **#007A68** (5.3:1; the accent teal reaches 2.5:1 on white, 7.2:1 on navy)
- Suggested tagline: Keep your sandboxes in check.

## Guidance for developers and AI coding agents

- Prefer SVG for logos and UI icons. Each SVG is a true vector containing paths, not embedded bitmaps, text or external fonts.
- PNG files are transparent RGBA exports; the dark badge has a deliberately filled navy rounded square, with transparent outer corners.
- Choose the primary logo on light backgrounds and dark-background variant on dark surfaces. Monochrome alternatives are included for restricted palettes.
- Use square icon variants for square UI slots, and the standalone mark when you need natural proportions. Keep aspect ratios and padding intact.
- `favicons/sandhopper-favicon.svg` and the 16 px sizes are drawn for 16 pixels, where a browser tab shows them; from 32 px on the PNGs show the mark itself.
- Use the optically simplified favicon SVG when supported, the multi-resolution ICO as fallback, and the 180px PNG for Apple touch icons. PWA PNG sizes are provided (not certified maskable; use `purpose: "any"`).
- Do not use the horizontal wordmark as a favicon. Do not recolor unless required by the theme and do not stretch, crop, rotate or redraw the mark.
- The grasshopper was traced from the approved raster logo concept, with flat brand colors and slight curve simplification. The letters of the wordmark are drawn: straight stems, round bowls, one stroke width.

Example HTML (assuming the whole kit is deployed under /assets/sandhopper/):

```html
<link rel="icon" type="image/svg+xml" href="/assets/sandhopper/favicons/sandhopper-favicon.svg">
<link rel="alternate icon" href="/assets/sandhopper/favicons/sandhopper-favicon.ico">
<link rel="apple-touch-icon" sizes="180x180" href="/assets/sandhopper/favicons/sandhopper-favicon-180x180.png">
<img src="/assets/sandhopper/logos/sandhopper-logo-horizontal-primary.svg" alt="Sandhopper">
```

See `brand-manifest.json` for the machine-readable file index.
