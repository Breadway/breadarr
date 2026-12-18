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
