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

    #[test]
    fn admin_polls_active_view_beyond_requests() {
        // ARR-51: detail and requests poll fast, slower views poll at a
        // longer cadence, and badges refresh from a cheap periodic fetch
        // instead of only as a side effect of visiting a tab.
        for needle in [
            "POLL_INTERVAL_MS",
            "pollIntervalForActiveView",
            "pollBadges",
            "endpointLoadedAt",
            "updated-pill",
            "renderUpdatedPill",
            "dataSnapshot",
            "backgroundRenderDeferred",
        ] {
            assert!(
                ADMIN_TEMPLATE.contains(needle),
                "admin UI is missing live-data support: {needle}"
            );
        }
        // The library detail view must be on the fast cadence.
        assert!(ADMIN_TEMPLATE.contains("state.detailId ? 5000 : 15000"));
    }

    #[test]
    fn admin_background_poll_skips_unchanged_renders() {
        // ARR-50/ARR-51: a poll whose payload matches the last rendered
        // snapshot must not replace the main DOM.
        assert!(ADMIN_TEMPLATE.contains("snap !== state.lastRenderedSnapshot"));
        assert!(ADMIN_TEMPLATE.contains("refresh(true, { poll: true })"));
    }

    #[test]
    fn admin_async_actions_have_pending_and_row_error_states() {
        // ARR-50: actions disable their initiating button with a busy
        // label and report failures on the affected row or card, and
        // first loads render skeleton rows instead of empty-state text.
        for needle in [
            "function runAction",
            "pendingActions",
            "actionErrorPill",
            "pendingAttrs",
            "aria-busy",
            "skeletonRows",
            "viewIsLoading",
            "state.loadFailed[state.tab] = true;",
            "Searching...",
            "Saving...",
            "Approving...",
        ] {
            assert!(
                ADMIN_TEMPLATE.contains(needle),
                "admin UI is missing async action state support: {needle}"
            );
        }
        // Rework: a foreground first-load failure renders right after
        // marking the view failed, so the skeleton is replaced instead
        // of staying on screen after the footer error fades.
        assert!(ADMIN_TEMPLATE.contains(
            "state.loadFailed[state.tab] = true;\n              setStatus('error: ' + e.message);"
        ));
        assert!(ADMIN_TEMPLATE.contains(
            "if (!pollHere) {\n              state.loadFailed[state.tab] = true;"
        ));
    }

    #[test]
    fn destructive_actions_use_inline_confirmations() {
        // ARR-54: the portal must not use native dialogs, its cancel
        // confirmation and disapprove editor live on the card with
        // pending states, and admin armed confirms go through a helper
        // that background polls defer rendering for.
        assert!(!PORTAL_TEMPLATE.contains("confirm('Cancel this request?')"));
        assert!(!PORTAL_TEMPLATE.contains("prompt('Reason"));
        for needle in [
            "confirmCancelId",
            "disapproveTargetId",
            "Yes, cancel request",
            "confirmDisapprove",
            "cardErrorPill",
        ] {
            assert!(PORTAL_TEMPLATE.contains(needle), "portal is missing: {needle}");
        }
        for needle in ["armDeleteConfirm", "disarmDeleteConfirm"] {
            assert!(ADMIN_TEMPLATE.contains(needle), "admin is missing: {needle}");
        }
    }

    #[test]
    fn web_ui_accessibility_basics() {
        // ARR-48: visible keyboard focus, switch and tab semantics,
        // keyboard reachable rows, labelled controls, and live regions
        // in both pages.
        for html in [ADMIN_TEMPLATE, PORTAL_TEMPLATE] {
            for needle in [
                ":focus-visible",
                "role=\"dialog\"",
                "aria-live=\"polite\"",
                "role=\"tablist\"",
                "role=\"tabpanel\"",
                "aria-label=",
            ] {
                assert!(html.contains(needle), "web UI is missing: {needle}");
            }
        }
        for needle in [
            "role=\"switch\"",
            "aria-checked=",
            "tabindex=\"0\"",
            "data-open-detail",
            "data-open-profile",
            "for=\"auth-token-input\"",
            "nav-tab-",
            "portalTabKeys",
        ] {
            assert!(
                ADMIN_TEMPLATE.contains(needle) || PORTAL_TEMPLATE.contains(needle),
                "web UI is missing accessibility support: {needle}"
            );
        }
        assert!(PORTAL_TEMPLATE.contains("for=\"login-user\""));
        assert!(PORTAL_TEMPLATE.contains("for=\"login-pass\""));
        assert!(PORTAL_TEMPLATE.contains("portal-tab-"));
    }

    #[test]
    fn profile_back_button_closes_detail_through_close_profile() {
        // ARR-51 follow-up: the detail Back button must go through
        // closeProfile so profileDetailId is cleared with the dirty
        // flag and the hash moves to the list route. An inline handler
        // that only clears profileDetail lets refresh and poll
        // rehydrate the detail from profileDetailId.
        assert!(ADMIN_TEMPLATE.contains("onclick=\"closeProfile()\""));
        assert!(!ADMIN_TEMPLATE.contains(
            "onclick=\"state.profileDetail=null; state.profileWeightsDirty=false; render();\""
        ));
        assert!(ADMIN_TEMPLATE.contains(
            "function closeProfile() {\n      state.profileDetail = null;\n      state.profileDetailId = null;\n      state.profileWeightsDirty = false;"
        ));
    }

    #[test]
    fn health_flagged_and_duplicate_rows_are_keyboard_reachable() {
        // ARR-48 follow-up: health flagged file rows and duplicate group
        // rows open episodes on click, so they carry the same focusable
        // row semantics as library, calendar, and stuck rows and route
        // through the data-open-episode keyboard handler.
        assert!(ADMIN_TEMPLATE.contains(
            "data-open-episode=\"${f.media_item_id}\" data-open-episode-id=\"${f.episode_id == null ? '' : f.episode_id}\""
        ));
        assert!(ADMIN_TEMPLATE.contains(
            "data-open-episode=\"${d.media_item_id}\" data-open-episode-id=\"${d.episode_id == null ? '' : d.episode_id}\""
        ));
        assert!(ADMIN_TEMPLATE.contains("else if (focused.dataset.openEpisode) openEpisode(focused.dataset.openEpisode, episodeArg);"));
    }

    #[test]
    fn pages_stay_self_contained() {
        assert!(ADMIN_TEMPLATE.contains("<title>breadarr admin</title>"));
        assert!(PORTAL_TEMPLATE.contains("<title>breadarr requests</title>"));
    }
}
