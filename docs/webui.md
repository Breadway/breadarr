# Web UI

The daemon embeds the admin and request pages along with their common CSS
and JavaScript. There is no frontend build step. The main typeface follows
the operating system; the monospace face is bundled.

## Artwork

Discover and Add Media use the optional `poster_url` and `overview` from
catalog search. Images load directly from the TMDB and TVDB artwork hosts,
without a Referer header. The browser can cache them according to the
provider's response. The provider still sees the client's IP and requested
image. No API credentials go in the artwork URL.

The daemon does not fetch or cache client supplied image URLs. The web
renderer and its content security policy restrict artwork to the provider
hosts. If artwork is absent, blocked by the network, or fails to load, the
same size title tile remains. Search and request actions do not depend on
images loading.

New requests and catalog additions retain the artwork URL and synopsis
returned for the chosen title. Approval carries that information into the
library. Existing titles without saved artwork use fallbacks; starting the
daemon and opening a library view do not trigger a metadata backfill.

The manual release picker marks the highest-scoring accepted release as
the recommended pick and explains that automatic searches may choose a
different release. Gate-rejected releases stay hidden until requested and
require an explicit override.

Set `web.jellyfin_watch_url` to the browser-facing Jellyfin page to show a
Watch action on ready requests. It opens Jellyfin rather than claiming to
know the Jellyfin item ID. Breadarr never publishes its private Jellyfin
connection setting as a browser link.

## Local verification

The daemon tests cover the embedded web contracts, permissions, and
completeness data. For rendered desktop and phone frames, build `breadarrd`
and run the browser smoke with Chromium and Python `websocket-client`:

```sh
cargo test --locked -p breadarrd api::routes::web::tests
cargo build --locked -p breadarrd
python breadarrd/tests/web-browser-smoke.py target/debug/breadarrd /tmp/arr-62-web
```

The smoke uses a disposable SQLite library and local fixture endpoints for
Jellyfin sign in, the qBittorrent Web API, and TPB candidate search. The
browser session supplies controlled catalog, season, and poster image
responses. The title matcher reads the local model cache by default
(`~/.cache/breadarr/models/all-MiniLM-L6-v2` or the
`BREADARR_SMOKE_MODEL_DIR` override). Add Media, request creation and
approval, candidate search and grab, gate refusal and confirmed override,
review rejection and approval, monitoring, and profile saves run through
the daemon's actual routes and background loop. These fixtures do not
verify live providers, configured Jellyfin, or a real downloader.
