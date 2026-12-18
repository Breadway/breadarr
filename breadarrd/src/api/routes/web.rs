//! Embedded web UIs. Each page template carries placeholders for the
//! shared design system (`web/shared.css`) and shared helpers
//! (`web/shared.js`); the daemon splices those in at serve time, so
//! browsers still receive one self-contained document per page and
//! there is no asset pipeline or filesystem path to get wrong at
//! runtime. The fonts the shared stylesheet references are bundled
//! under `web/fonts/` (Fontsource woff2 subsets, OFL 1.1) and served
//! from this daemon: no CDN dependency, so the CSP needs no external
//! font exceptions.
//!
//! URL layout matters for the edge policy: `/` is the user request portal,
//! `/request` is its alias, and the admin console lives only at `/admin`.
//! That lets Cloudflare Access protect exactly the admin page (`/admin*`)
//! without gating the household-facing portal. The bundled fonts sit
//! outside `/admin*` on purpose: the portal needs its own typography
//! without presenting Cloudflare credentials first.

use axum::http::{header, HeaderValue};
use axum::response::Html;

const SHARED_CSS: &str = include_str!("../../../web/shared.css");
const SHARED_JS: &str = include_str!("../../../web/shared.js");
const ADMIN_TEMPLATE: &str = include_str!("../../../web/index.html");
const PORTAL_TEMPLATE: &str = include_str!("../../../web/request.html");

const CSS_PLACEHOLDER: &str = "/*__BREADARR_SHARED_CSS__*/";
const JS_PLACEHOLDER: &str = "/*__BREADARR_SHARED_JS__*/";

/// Splice the shared design system and helpers into a page template.
/// A template missing a placeholder would ship unstyled: the tests
/// below pin both templates to carry each placeholder exactly once.
fn assemble(template: &str) -> String {
    template
        .replace(CSS_PLACEHOLDER, SHARED_CSS)
        .replace(JS_PLACEHOLDER, SHARED_JS)
}

/// Admin console (library, requests, review, health, profiles).
pub async fn admin_index() -> Html<String> {
    Html(assemble(ADMIN_TEMPLATE))
}

/// Jellyfin-backed user request portal.
pub async fn request_portal() -> Html<String> {
    Html(assemble(PORTAL_TEMPLATE))
}

type FontResponse = ([(axum::http::HeaderName, HeaderValue); 2], &'static [u8]);

fn font(bytes: &'static [u8]) -> FontResponse {
    (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("font/woff2"),
            ),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=31536000, immutable"),
            ),
        ],
        bytes,
    )
}

/// Bundled subsets the shared stylesheet declares. Variable JetBrains
/// Mono covers the 400/500/600 weights the pages use.
pub async fn varela_round_latin() -> FontResponse {
    font(include_bytes!("../../../web/fonts/varela-round-latin.woff2"))
}

pub async fn varela_round_latin_ext() -> FontResponse {
    font(include_bytes!("../../../web/fonts/varela-round-latin-ext.woff2"))
}

pub async fn jetbrains_mono_latin() -> FontResponse {
    font(include_bytes!("../../../web/fonts/jetbrains-mono-latin.woff2"))
}

pub async fn jetbrains_mono_latin_ext() -> FontResponse {
    font(include_bytes!("../../../web/fonts/jetbrains-mono-latin-ext.woff2"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn occurrences(haystack: &str, needle: &str) -> usize {
        haystack.matches(needle).count()
    }

    #[test]
    fn both_templates_carry_each_shared_placeholder_once() {
        for template in [ADMIN_TEMPLATE, PORTAL_TEMPLATE] {
            assert_eq!(occurrences(template, CSS_PLACEHOLDER), 1);
            assert_eq!(occurrences(template, JS_PLACEHOLDER), 1);
        }
    }

    #[test]
    fn assembled_pages_share_one_design_system_without_cdn_fonts() {
        for template in [ADMIN_TEMPLATE, PORTAL_TEMPLATE] {
            let page = assemble(template);
            assert!(!page.contains(CSS_PLACEHOLDER));
            assert!(!page.contains(JS_PLACEHOLDER));
            // Tokens and helpers come from the single shared copy.
            assert_eq!(occurrences(&page, "--jellyfin-purple: #aa5cc3"), 1);
            assert_eq!(occurrences(&page, "function fmtBytes("), 1);
            assert_eq!(occurrences(&page, "function escHtml("), 1);
            assert_eq!(occurrences(&page, "function applyPalette("), 1);
            // The drifted portal formatter now ships the admin version
            // that drops the nanosecond fraction from timestamps.
            assert!(page.contains(".replace(/\\.\\d+/, '')"));
            // No external font dependency sneaks back in.
            assert!(!page.contains("fonts.googleapis.com"));
            assert!(!page.contains("fonts.gstatic.com"));
        }
    }

    #[test]
    fn catalog_cards_render_posters_and_the_portal_hides_raw_ids() {
        // Both catalog views render provider artwork when the DTO carries
        // it, with a letter tile when it does not.
        assert!(PORTAL_TEMPLATE.contains("item.poster_url"));
        assert!(PORTAL_TEMPLATE.contains("item.overview"));
        assert!(ADMIN_TEMPLATE.contains("r.poster_url"));
        assert!(ADMIN_TEMPLATE.contains("r.overview"));
        assert!(SHARED_CSS.contains(".catalog-poster"));
        // Household users never see the raw catalog id or provider name on
        // a Discover card; the admin Add view keeps its ID line.
        assert!(!PORTAL_TEMPLATE.contains("#${escHtml(item.external_id)}"));
        assert!(!PORTAL_TEMPLATE.contains("${isTv ? 'TVDB' : 'TMDB'} catalog"));
        assert!(ADMIN_TEMPLATE.contains("ID #${escHtml(r.external_id)}"));
    }

    #[test]
    fn series_detail_orders_seasons_newest_first_with_jump_bar() {
        // Newest season renders first and episodes stay in airing order.
        assert!(ADMIN_TEMPLATE.contains("map(Number).sort((a, b) => b - a)"));
        assert!(ADMIN_TEMPLATE.contains("a.episode_number - b.episode_number"));
        // The jump bar is pinned at the top of the detail body and each
        // chip can open a collapsed season before scrolling to it.
        assert!(ADMIN_TEMPLATE.contains("class=\"season-jump card\""));
        assert!(ADMIN_TEMPLATE.contains("function jumpToSeason(sNum)"));
        assert!(ADMIN_TEMPLATE.contains("el.open = true"));
        // Completed seasons collapse by default via native details, with
        // an explicit admin choice recorded across re-renders.
        assert!(ADMIN_TEMPLATE.contains("<details class=\"season-card\""));
        assert!(ADMIN_TEMPLATE.contains("!info.complete"));
        assert!(ADMIN_TEMPLATE.contains("ontoggle=\"state.openSeasons["));
        // Next Missing follows the same newest-first order.
        assert!(ADMIN_TEMPLATE.contains("b.season_number - a.season_number"));
    }

    #[test]
    fn library_badge_counts_only_monitored_missing_and_hides_at_zero() {
        assert!(ADMIN_TEMPLATE.contains("m.monitored ? (m.missing_count || 0) : 0"));
        assert!(ADMIN_TEMPLATE.contains("missingBadge.style.display = missing ? 'inline-flex' : 'none'"));
        assert!(ADMIN_TEMPLATE.contains("id=\"badge-missing\" style=\"display:none\""));
    }

    #[test]
    fn quality_profile_editor_unifies_ranges_tracks_dirty_and_previews() {
        // One shared range for slider and number on every row.
        assert_eq!(occurrences(&ADMIN_TEMPLATE, "max=\"${WEIGHT_MAX}\""), 2);
        assert!(!ADMIN_TEMPLATE.contains("max=\"6\""));
        assert!(ADMIN_TEMPLATE.contains("const WEIGHT_MAX = 20;"));
        // Dirty state against the saved snapshot, with a Back guard and a
        // two-click Reset, and no internal keys shown as labels.
        assert!(ADMIN_TEMPLATE.contains("function profileDirty()"));
        assert!(ADMIN_TEMPLATE.contains("profileConfirmDiscard"));
        assert!(ADMIN_TEMPLATE.contains("Confirm Discard Changes"));
        assert!(ADMIN_TEMPLATE.contains("profileConfirmReset"));
        assert!(ADMIN_TEMPLATE.contains("Confirm Reset to Defaults"));
        assert!(!ADMIN_TEMPLATE.contains("<span class=\"dim mono\">(${key})</span>"));
        // Every server axis has an editor row, dub included.
        assert!(ADMIN_TEMPLATE.contains("['dub', 'Dub / Multi-Audio'"));
        // Live effect preview with saved and current scores per example.
        assert!(ADMIN_TEMPLATE.contains("WEIGHT_EXAMPLES"));
        assert!(ADMIN_TEMPLATE.contains("function previewScore(w, ex, kind)"));
        assert!(ADMIN_TEMPLATE.contains("id=\"profile-preview\""));
        // A refresh must not clobber unsaved edits.
        assert!(ADMIN_TEMPLATE.contains("const wasDirty ="));
    }

    #[test]
    fn shared_stylesheet_only_references_bundled_font_files() {
        for file in [
            "/web/fonts/varela-round-latin.woff2",
            "/web/fonts/varela-round-latin-ext.woff2",
            "/web/fonts/jetbrains-mono-latin.woff2",
            "/web/fonts/jetbrains-mono-latin-ext.woff2",
        ] {
            assert!(SHARED_CSS.contains(file), "missing @font-face for {file}");
        }
        assert!(!SHARED_CSS.contains("https://"));
    }
}
