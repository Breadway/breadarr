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
            assert_eq!(occurrences(&page, "function fmtRelativeDate("), 1);
            assert_eq!(occurrences(&page, "function trapDialogTab("), 1);
            // The drifted portal formatter now ships the admin version
            // that drops the nanosecond fraction from timestamps.
            assert!(page.contains(".replace(/\\.\\d+/, '')"));
            // No external font dependency sneaks back in.
            assert!(!page.contains("fonts.googleapis.com"));
            assert!(!page.contains("fonts.gstatic.com"));
        }
    }

    #[test]
    fn catalog_grids_render_posters_without_raw_ids() {
        // Both catalog views render provider artwork when the DTO carries
        // it, with a letter tile when it does not.
        assert!(PORTAL_TEMPLATE.contains("item.poster_url"));
        assert!(PORTAL_TEMPLATE.contains("item.overview"));
        assert!(ADMIN_TEMPLATE.contains("r.poster_url"));
        assert!(ADMIN_TEMPLATE.contains("r.overview"));
        assert!(SHARED_CSS.contains(".catalog-poster"));
        assert!(PORTAL_TEMPLATE.contains("catalog-grid"));
        assert!(ADMIN_TEMPLATE.contains("catalog-grid"));
        assert!(SHARED_JS.contains("referrerpolicy=\"no-referrer\""));
        assert!(!PORTAL_TEMPLATE.contains("#${escHtml(item.external_id)}"));
        assert!(!PORTAL_TEMPLATE.contains("${isTv ? 'TVDB' : 'TMDB'} catalog"));
        assert!(!ADMIN_TEMPLATE.contains("ID #${escHtml(r.external_id)}"));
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
        assert_eq!(occurrences(ADMIN_TEMPLATE, "max=\"${WEIGHT_MAX}\""), 2);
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
    fn portal_cards_hide_raw_release_and_state_detail() {
        // ARR-49: the portal must not render the grabbed release title or
        // score, nor echo the raw download state string. The quality
        // strip and the status pill carry the household useful version,
        // and non-admin API responses strip the same fields server side
        // (pinned by the route tests in api/mod.rs). The admin console
        // keeps its Grabbed line, so the fields stay on the DTO.
        assert!(!PORTAL_TEMPLATE.contains("release_raw_title"));
        assert!(!PORTAL_TEMPLATE.contains("release_score"));
        assert!(!PORTAL_TEMPLATE.contains("Grabbed:"));
        assert!(!PORTAL_TEMPLATE.contains("${escHtml(d.state)}"));
        assert!(PORTAL_TEMPLATE.contains("d.state === 'failed'"));
        assert!(SHARED_JS.contains("function fmtRelativeDate(s,"));
        assert!(PORTAL_TEMPLATE.contains("${fmtRelativeDate(r.created_at)}"));
        assert!(PORTAL_TEMPLATE.contains("title=\"${escHtml(fmtDate(r.created_at))}\""));
        assert!(ADMIN_TEMPLATE.contains("Grabbed: ${escHtml(r.release_raw_title)}"));
    }

    #[test]
    fn admin_switches_render_a_knob_at_every_site() {
        // ARR-41: role and aria-checked landed with the ARR-48
        // accessibility pass, but the .switch-knob CSS had no markup to
        // position, so on and off differed by fill colour alone. Every
        // switch button template must now carry the knob span, and the
        // checked rule must move it.
        let switches = occurrences(ADMIN_TEMPLATE, "class=\"switch ${");
        let knobs = occurrences(ADMIN_TEMPLATE, "<span class=\"switch-knob\"");
        assert_eq!(switches, 4, "expected the four known switch sites");
        assert_eq!(knobs, switches, "every switch site must render a knob");
        assert!(SHARED_CSS.contains(".switch.checked .switch-knob"));
        assert!(SHARED_CSS.contains("transform: translateX(16px)"));
        // The portal has no switches: pin that so a future portal toggle
        // cannot copy the knobless pattern unnoticed.
        assert!(!PORTAL_TEMPLATE.contains("class=\"switch "));
    }

    #[test]
    fn number_shortcuts_follow_sidebar_order_and_r_refreshes() {
        // ARR-42: the old hardcoded array put history second while the
        // sidebar puts Add Media second, so every number key except 1
        // opened the wrong tab. The handler now derives the order from
        // the nav items in DOM order, and this test also pins the
        // sidebar order itself so a markup reorder is a conscious
        // change to both sides at once.
        let sidebar_order = [
            "library",
            "add",
            "requests",
            "calendar",
            "review",
            "stuck",
            "history",
            "health",
            "profiles",
        ];
        let mut cursor = 0usize;
        for tab in sidebar_order {
            let needle = format!("data-tab=\"{tab}\"");
            let found = ADMIN_TEMPLATE[cursor..]
                .find(&needle)
                .unwrap_or_else(|| panic!("sidebar tab {tab} missing or out of order"));
            cursor += found + needle.len();
        }
        assert!(ADMIN_TEMPLATE.contains("document.querySelectorAll('.nav-item')"));
        assert!(ADMIN_TEMPLATE.contains("el.dataset.tab"));
        assert!(!ADMIN_TEMPLATE.contains(
            "const tabs = ['library', 'history', 'review', 'add', 'stuck', 'calendar', 'health', 'profiles', 'requests'];"
        ));
        // Lowercase r must work: the help modal and the Refresh button
        // title advertise R, which readers reasonably type without Shift.
        assert!(ADMIN_TEMPLATE.contains("e.key === 'r' || e.key === 'R'"));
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
                "role=\"dialog\"",
                "aria-live=\"polite\"",
                "role=\"tablist\"",
                "role=\"tabpanel\"",
                "aria-label=",
            ] {
                assert!(html.contains(needle), "web UI is missing: {needle}");
            }
        }
        assert!(SHARED_CSS.contains(":focus-visible"));
        for needle in [
            "role=\"switch\"",
            "aria-checked=",
            "tabindex=\"0\"",
            "<button class=\"library-open\"",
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
        // rehydrate the detail from profileDetailId. Integrated form:
        // the wave two dirty guard wraps the same closeProfile exit, so
        // Back calls profileBack, which arms a discard confirmation
        // while dirty and otherwise closes through closeProfile.
        assert!(ADMIN_TEMPLATE.contains("onclick=\"profileBack()\""));
        assert!(ADMIN_TEMPLATE.contains(
            "function profileBack() {\n      if (profileDirty() && !state.profileConfirmDiscard) {"
        ));
        assert!(ADMIN_TEMPLATE.contains("      closeProfile();\n    }"));
        assert!(!ADMIN_TEMPLATE.contains(
            "onclick=\"state.profileDetail=null; state.profileWeightsDirty=false; render();\""
        ));
        assert!(ADMIN_TEMPLATE.contains(
            "function closeProfile() {\n      state.profileDetail = null;\n      state.profileDetailId = null;"
        ));
        assert!(ADMIN_TEMPLATE.contains("state.profileWeightsDirty = false;"));
    }

    #[test]
    fn health_flagged_and_duplicate_rows_are_keyboard_reachable() {
        // ARR-48 follow-up: health flagged file rows and duplicate group
        // rows open episodes on click, so they carry the same focusable
        // row semantics as library and calendar rows and route through
        // the data-open-episode keyboard handler.
        assert!(ADMIN_TEMPLATE.contains(
            "data-open-episode=\"${f.media_item_id}\" data-open-episode-id=\"${f.episode_id == null ? '' : f.episode_id}\""
        ));
        assert!(ADMIN_TEMPLATE.contains(
            "data-open-episode=\"${d.media_item_id}\" data-open-episode-id=\"${d.episode_id == null ? '' : d.episode_id}\""
        ));
        assert!(ADMIN_TEMPLATE.contains("else if (focused.dataset.openEpisode) openEpisode(focused.dataset.openEpisode, episodeArg);"));
    }

    #[test]
    fn portal_has_no_theme_swatches_and_small_headers_collapse() {
        // ARR-46: household portal users no longer get the developer
        // accent picker on the login screen or in the signed-in header,
        // and neither header wraps to three rows on a phone. The
        // swatches stay where they belong: the admin sidebar footer.
        assert!(!PORTAL_TEMPLATE.contains("theme-swatch"));
        assert!(!PORTAL_TEMPLATE.contains("themeSwatches"));
        assert!(!PORTAL_TEMPLATE.contains("bread-theme accent:"));
        assert_eq!(occurrences(ADMIN_TEMPLATE, "data-palette="), 4);
        // Portal phones: brand and account controls above the content and
        // one shared tablist that moves to the bottom edge.
        assert!(PORTAL_TEMPLATE.contains(".portal-header-left { display: contents; }"));
        assert!(PORTAL_TEMPLATE.contains("position: fixed; z-index: 25; inset: auto 0 0;"));
        assert!(PORTAL_TEMPLATE.contains(".portal-user-pill"));
        let login = PORTAL_TEMPLATE.split("function renderLogin()").nth(1).unwrap()
            .split("const portalStatuses").next().unwrap();
        assert!(!login.contains("href=\"/admin\""));
        // Admin phones: secondary topbar controls and the daemon pill
        // collapse instead of wrapping to another button row.
        assert!(ADMIN_TEMPLATE.contains(".topbar-secondary-extra, .theme-toggle { display: none; }"));
        assert!(ADMIN_TEMPLATE.contains("#daemon-pill { display: none; }"));
        assert!(ADMIN_TEMPLATE.contains("topbar-secondary-extra"));
        // Modal closers lead with an X everywhere, with the Esc hint
        // present in markup but hidden for coarse (touch) pointers in
        // the shared stylesheet, where a keyboard cannot be assumed.
        for html in [ADMIN_TEMPLATE, PORTAL_TEMPLATE] {
            assert!(html.contains("modal-close"), "missing modal close button");
            assert!(html.contains("&times;"), "missing X close glyph");
            assert!(!html.contains(">Esc</button>"), "bare Esc close label remains");
        }
        assert!(SHARED_CSS.contains("@media (pointer: coarse)"));
        assert!(SHARED_CSS.contains(".esc-hint { display: none; }"));
    }

    #[test]
    fn admin_chrome_uses_plain_english_for_pipeline_and_health() {
        // ARR-47: implementation details belong in logs and API
        // responses, not in chrome the operator reads. The quality
        // header already landed as Scoring Weights with an earlier
        // batch; pin it here along with the remaining strings.
        assert!(!ADMIN_TEMPLATE.contains("PUT /quality-profiles"));
        assert!(!ADMIN_TEMPLATE.contains("(full replacement)"));
        assert!(ADMIN_TEMPLATE.contains(": Scoring Weights <span"));
        assert!(!ADMIN_TEMPLATE.contains("grabbed_at DESC, max 200"));
        assert!(ADMIN_TEMPLATE.contains("Latest 200 releases"));
        assert!(!ADMIN_TEMPLATE.contains("from media_file_probe"));
        assert!(ADMIN_TEMPLATE.contains("Files needing attention"));
        assert!(!ADMIN_TEMPLATE.contains("title=\"GET /health\""));
        assert!(!ADMIN_TEMPLATE.contains("title=\"GET /health/detail\""));
        // Never-run cycles are omitted from the pill rather than
        // rendered as a bare trailing dash, with a plain fallback
        // when no cycle has run at all.
        assert!(!ADMIN_TEMPLATE.contains("\\u2013"));
        assert!(ADMIN_TEMPLATE.contains("'cycles: not run yet'"));
        assert!(ADMIN_TEMPLATE.contains("parts.join("));
        // The health header pill reflects any failed cycle, not only
        // a halted search, and admits unknown status before data loads.
        assert!(ADMIN_TEMPLATE.contains("const anyCycleFail = cycles.some("));
        assert!(ADMIN_TEMPLATE.contains("A cycle failed"));
        assert!(ADMIN_TEMPLATE.contains("Status unknown"));
    }

    #[test]
    fn history_downloading_filter_includes_grabbed_releases() {
        assert!(ADMIN_TEMPLATE.contains("function historyMatchesFilter(release, filter)"));
        assert!(ADMIN_TEMPLATE.contains(
            "if (filter === 'downloading') return release.status === 'grabbed' || release.status === 'downloading';"
        ));
        assert!(ADMIN_TEMPLATE.contains("return status === 'grabbed' ? 'Downloading' : status;"));
        assert!(ADMIN_TEMPLATE.contains("data-history-filter=\"${key}\""));
    }

    #[test]
    fn stuck_picker_rows_have_separate_actions_and_focus_return() {
        assert!(!ADMIN_TEMPLATE.contains("class=\"card list-row clickable stuck-item\""));
        assert!(ADMIN_TEMPLATE.contains("<article class=\"card list-row stuck-item\">"));
        assert!(ADMIN_TEMPLATE.contains("stuck-pick-stalled-"));
        assert!(ADMIN_TEMPLATE.contains("stuck-pick-maxed-"));
        assert!(ADMIN_TEMPLATE.contains("aria-label=\"Pick a release for "));
        assert!(ADMIN_TEMPLATE.contains("aria-label=\"Open details for "));
        assert!(ADMIN_TEMPLATE.contains("state.candidatesReturnFocusId = openerId"));
        assert!(ADMIN_TEMPLATE.contains(
            "return target && !target.disabled ? target : document.querySelector('.nav-item.active');"
        ));
        assert!(ADMIN_TEMPLATE.contains("openEpisodePicker(${g.media_item_id}, ${g.episode_id == null ? 'null' : g.episode_id}, this.id)"));
        assert!(SHARED_JS.contains("target = typeof fallbackFocus === 'function' ? fallbackFocus() : fallbackFocus;"));
    }

    #[test]
    fn candidate_picker_explains_recommendation_without_auto_claim() {
        assert!(ADMIN_TEMPLATE.contains("const recommendedIdx = accepted.length ? accepted[0][0] : null;"));
        assert!(ADMIN_TEMPLATE.contains("candidate-recommended\">Recommended pick</span>"));
        assert!(ADMIN_TEMPLATE.contains(
            "Highest score among accepted releases. Automatic searches may choose a different release."
        ));
        assert!(!ADMIN_TEMPLATE.contains("Auto-grab choice"));
    }

    #[test]
    fn pages_stay_self_contained() {
        assert!(ADMIN_TEMPLATE.contains("<title>breadarr admin</title>"));
        assert!(PORTAL_TEMPLATE.contains("<title>breadarr requests</title>"));
    }
}
