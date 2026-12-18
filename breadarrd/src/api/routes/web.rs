//! Embedded web UIs. Both pages are self-contained single files (CSS and
//! JS inline) so the daemon serves them with no asset pipeline or extra
//! dependency: `include_str!` bakes them into the binary, and there is no
//! filesystem path to get wrong at runtime.
//!
//! URL layout matters for the edge policy: `/` is the user request portal,
//! `/request` is its alias, and the admin console lives only at `/admin`.
//! That lets Cloudflare Access protect exactly the admin page (`/admin*`)
//! without gating the household-facing portal.

use axum::response::Html;

const ADMIN_HTML: &str = include_str!("../../../web/index.html");
const PORTAL_HTML: &str = include_str!("../../../web/request.html");

/// Admin console (library, requests, review, health, profiles).
pub async fn admin_index() -> Html<&'static str> {
    Html(ADMIN_HTML)
}

/// Jellyfin-backed user request portal.
pub async fn request_portal() -> Html<&'static str> {
    Html(PORTAL_HTML)
}

#[cfg(test)]
mod tests {
    use super::{ADMIN_HTML, PORTAL_HTML};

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
                ADMIN_HTML.contains(needle),
                "admin UI is missing live-data support: {needle}"
            );
        }
        // The library detail view must be on the fast cadence.
        assert!(ADMIN_HTML.contains("state.detailId ? 5000 : 15000"));
    }

    #[test]
    fn admin_background_poll_skips_unchanged_renders() {
        // ARR-50/ARR-51: a poll whose payload matches the last rendered
        // snapshot must not replace the main DOM.
        assert!(ADMIN_HTML.contains("snap !== state.lastRenderedSnapshot"));
        assert!(ADMIN_HTML.contains("refresh({ background: true })"));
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
                ADMIN_HTML.contains(needle),
                "admin UI is missing async action state support: {needle}"
            );
        }
        // Rework: a foreground first-load failure renders right after
        // marking the view failed, so the skeleton is replaced instead
        // of staying on screen after the footer error fades.
        assert!(ADMIN_HTML.contains(
            "state.loadFailed[state.tab] = true;\n          setStatus('error: ' + e.message);"
        ));
        assert!(ADMIN_HTML.contains("if (!background) {\n          state.loadFailed[state.tab] = true;"));
    }

    #[test]
    fn destructive_actions_use_inline_confirmations() {
        // ARR-54: the portal must not use native dialogs, its cancel
        // confirmation and disapprove editor live on the card with
        // pending states, and admin armed confirms go through a helper
        // that background polls defer rendering for.
        assert!(!PORTAL_HTML.contains("confirm('Cancel this request?')"));
        assert!(!PORTAL_HTML.contains("prompt('Reason"));
        for needle in [
            "confirmCancelId",
            "disapproveTargetId",
            "Yes, cancel request",
            "confirmDisapprove",
            "cardErrorPill",
        ] {
            assert!(PORTAL_HTML.contains(needle), "portal is missing: {needle}");
        }
        for needle in ["armDeleteConfirm", "disarmDeleteConfirm"] {
            assert!(ADMIN_HTML.contains(needle), "admin is missing: {needle}");
        }
    }

    #[test]
    fn web_ui_accessibility_basics() {
        // ARR-48: visible keyboard focus, switch and tab semantics,
        // keyboard reachable rows, labelled controls, and live regions
        // in both pages.
        for html in [ADMIN_HTML, PORTAL_HTML] {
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
                ADMIN_HTML.contains(needle) || PORTAL_HTML.contains(needle),
                "web UI is missing accessibility support: {needle}"
            );
        }
        assert!(PORTAL_HTML.contains("for=\"login-user\""));
        assert!(PORTAL_HTML.contains("for=\"login-pass\""));
        assert!(PORTAL_HTML.contains("portal-tab-"));
    }

    #[test]
    fn pages_stay_self_contained() {
        assert!(ADMIN_HTML.contains("<title>breadarr admin</title>"));
        assert!(PORTAL_HTML.contains("<title>breadarr requests</title>"));
    }
}
