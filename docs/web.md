# The web build

`apps/hallway-web` runs the desktop's egui front-end on a canvas in the browser, compiled
to WebAssembly. Everything else is the same engine, commands and view as the other apps. There is
no handwritten JavaScript: Trunk writes the page's loader.

```sh
cargo install trunk --locked   # once
cargo xtask web                # builds into out/web
cd out/web && python3 -m http.server 8080   # or any static server; localhost or HTTPS
```

`trunk serve apps/hallway-web/index.html` rebuilds on change while you work.

| Address | Runs |
|---|---|
| `/` | The fixture persona `busy-org` (no account, no network) |
| `/?scenario=new-user` | Another persona |
| `/?graph` (optionally `&client=<id>&tenant=<tenant>`) | Your account through Microsoft Graph |
| `?dark` | Dark colours (otherwise the browser's preference) |
| `?theme=catppuccin-mocha` | A colour theme (README lists them) |

Times read in the browser's time zone and its language's region (`navigator.language`).

## Signing in

`?graph` sends the page to Microsoft's sign-in with PKCE and a random state; Microsoft sends the
person back to the same address with a code, which the page trades for tokens through `fetch`
(`crates/web`). The app registration (docs/graph.md) needs, besides what the desktop uses:

- the platform **Single-page application** with the page's address as a redirect URI
  (`http://localhost:8080/` while trying it, then the address it is served from): Microsoft
  answers token requests from a page only for that platform;
- the same delegated permissions as the desktop.

`client` names another registration (or build with `HALLWAY_CLIENT_ID` set); without it,
the app's own is used, which has `http://localhost:8080/` as its single-page redirect, so it
works while trying the page locally; serving it from another address needs that address added to
the registration, or a registration of your own. `tenant` defaults to `organizations`.

Tokens stay in the page's memory. Nothing is kept in the browser's storage except the one-time
verifier and state during the redirect (session storage, removed on return). Reloading the page
signs in again, which Microsoft's own session usually makes a quick redirect. Requests reach only
`login.microsoftonline.com` and `graph.microsoft.com`, the same allowlist as the desktop
(`MicrosoftOnly`).

## What differs from the desktop

- **Fonts:** Inter Variable (regular, semibold, and bold), egui's bundled fallback faces, and the
  colour emoji face (about 5.8 MB of the wasm). The browser's fonts aren't used, so scripts those
  faces lack show as boxes (the desktop asks the installed fonts).
- **Settings and the saved copy** aren't kept: shortcuts and time settings last for the page's
  life, and there is no offline copy.
- **Files** dropped on the page are read by the browser and shared like the desktop's; `/upload
  path` can't read paths in a browser.
- **Agents:** no control channel in a page. The headless host (`hallway-cli mcp`) and the
  desktop and terminal apps have it.
- **Screen readers:** egui's web screen reader speaks focus changes through the browser's speech
  synthesis; the full accessibility tree is a desktop feature (AccessKit).

## Security headers and Content-Security-Policy

`apps/hallway-web/index.html` ships a `<meta http-equiv="Content-Security-Policy">` policy and
`<meta name="referrer" content="no-referrer">` matching `MicrosoftOnly`:

- `connect-src` is limited to `'self'` and Microsoft's sign-in, Graph, and file-download hosts.
  If you deploy with a cross-origin `?relay=`, proxy the relay under the same origin or serve a
  matching HTTP `Content-Security-Policy` header that includes your relay origin (and remove the
  restrictive `connect-src` entry from the meta tag, since browsers enforce the intersection of
  multiple CSPs).
- `style-src 'self'` loads styles from `style.css` (blocking injected `<style>` elements), while
  `style-src-attr 'unsafe-inline'` allows `eframe`'s canvas/IME element positioning.
- `script-src 'self' 'wasm-unsafe-eval' 'unsafe-inline'` allows WebAssembly compilation and
  Trunk's generated `<script type="module">` bootstrapper, while `script-src-attr 'none'` blocks
  inline event handlers. Static hosts SHOULD also send `X-Content-Type-Options: nosniff` and
  `Content-Security-Policy: frame-ancestors 'none'` (browsers ignore `frame-ancestors` in `<meta>`
  tags), and may replace `'unsafe-inline'` with the SHA-256 hash of Trunk's built `<script>` tag.
