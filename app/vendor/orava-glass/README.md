# Liquid Glass UI — upstream registry snapshot

Source: https://github.com/bilalgursen/liquid-glass

Copyright (c) 2026 Bilal Abdullah Gürşen. [MIT license](LICENSE).

The files under `src/` are unchanged UTF-8 registry sources from 2026-12-13.
The registry path prefix `src/components/liquid-glass/` is mapped to `src/`.
The per-file SHA-256 values in [SHA256SUMS](SHA256SUMS) match the six components
from the approved Orava preview, including the shared renderer, without any
formatting, renaming of files, or line-ending changes.

- [Tabs](https://liquidglass.onemorethink.dev/r/tabs.json)
- [Select](https://liquidglass.onemorethink.dev/r/select.json)
- [Search](https://liquidglass.onemorethink.dev/r/search.json)
- [Card](https://liquidglass.onemorethink.dev/r/card.json)
- [Button](https://liquidglass.onemorethink.dev/r/button.json)
- [Switch](https://liquidglass.onemorethink.dev/r/switch.json)

The upstream snapshot is not the application's design-token source. Orava's
bindings, fallback controls and feature integration live in `app/src/`. Update
the snapshot as a unit, compare hashes and licenses, then check both windows.
Do not run a registry installer or request assets from a CDN at runtime.

## Rendering boundary

The shared module-level WebGL2 engine renders to an offscreen canvas and copies
each view to a 2D canvas. It uses the host window's own DOM, not a desktop
capture API. The Switch control has a separate lazy, shared rendering runtime;
neither renderer needs a context per card. Never enable continuous (`live`)
redrawing for clipboard history. Mark sensitive DOM regions with
`data-glass-skip` and retain the app's restricted image policy. The renderer
must not receive untrusted HTML, remote styles or remote image URLs.

## UI SDK

Both upstream dependencies are pinned to `0.1.0-beta.13`, with SHA-512 integrity
values recorded in the repository lockfile. They ship identical copies of the
[Apache License 2.0](LICENSE-UI-SDK), with no separate NOTICE file.

- [@ui-sdk/core](https://github.com/vercel-labs/ui/tree/main/packages/core)
- [@ui-sdk/react](https://github.com/vercel-labs/ui/tree/main/packages/react)

The SDK has no other direct runtime dependencies. React, React DOM and optionally
React types are existing peer dependencies of the application. Both packages
are bundled locally. The two peer-compatible versions must be updated together.
