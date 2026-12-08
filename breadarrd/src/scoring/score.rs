use crate::parser::{Codec, ParsedRelease, Source};

use super::profile::{ProfileKind, QualityProfile};

/// Static, profile-free ordering of the quality axes `score` weights, for
/// ranking a whole candidate batch *before* any item has been title-matched
/// to a media item (and therefore before its profile is known). Highest is
/// best; seeders are deliberately not part of this key because they are
/// already the caller's tiebreaker and are not a quality axis.
///
/// Normal acquisition paths already compare full scores before grabbing.
/// The RSS feed path is the exception: it sees a newest-first stream and
/// used to act on the first item that resolved to a target, so a 480p
/// release published one minute after an otherwise identical 1080p one won
/// purely by arriving first (ARR-16: 480p scored 13.48 while the 1080p
/// release in the same feed window scored 19.48).
///
/// `has_dub` sits last, after the axes that describe the video itself: it
/// breaks ties between otherwise-equal releases (the sub-vs-dual-audio
/// case) without ever letting a 480p dub outrank a 1080p sub.
/// `has_dub` comes before `is_repack`: a dub is a categorical improvement
/// (the whole point of a dub upgrade) while a repack only says a prior
/// encode was fixed, so a dub must be able to supersede a repack sub at equal
/// video quality. Both still sit after the axes that describe the video
/// itself, so a 480p dub can never outrank a 1080p sub.
pub type QualityRank = (u8, u8, u8, bool, bool);

pub fn quality_rank(parsed: &ParsedRelease) -> QualityRank {
    (
        resolution_tier(parsed.resolution) as u8,
        source_tier(parsed.source) as u8,
        codec_tier(parsed.codec) as u8,
        parsed.has_dub,
        parsed.is_repack,
    )
}

pub fn score(parsed: &ParsedRelease, seeders: u32, has_hdr: bool, profile: &QualityProfile) -> f32 {
    let w = &profile.weights;
    let mut total = 0.0;

    total += w.seeder * seeder_score(seeders);
    total += w.resolution_tier * resolution_tier(parsed.resolution);
    total += w.source_tier * source_tier(parsed.source);
    total += w.codec_tier * codec_tier(parsed.codec);

    if parsed.bit_depth == Some(10) {
        total += w.bit_depth;
    }
    if parsed.container.as_deref() == Some("mkv") {
        total += w.container;
    }
    if let Some(group) = &parsed.group {
        if profile
            .group_allowlist
            .iter()
            .any(|g| g.eq_ignore_ascii_case(group))
        {
            total += w.group_allowlist;
        }
    }
    if parsed.is_repack {
        total += w.repack;
    }
    if has_hdr && profile.kind == ProfileKind::Movie {
        total += w.hdr;
    }
    if parsed.has_dub {
        total += w.dub;
    }

    total
}

/// Log-scaled so 5 vs 50 seeders matters far more than 400 vs 4000.
fn seeder_score(seeders: u32) -> f32 {
    ((seeders as f32) + 1.0).ln()
}

/// An unparsed resolution scores the same as the bottom tier: no signal
/// either way, not a reason to reject, but not a reason to prefer it either.
fn resolution_tier(resolution: Option<u32>) -> f32 {
    match resolution {
        Some(r) if r >= 2160 => 3.0,
        Some(r) if r >= 1080 => 2.0,
        Some(r) if r >= 720 => 1.0,
        _ => 0.0,
    }
}

/// Explicit tiers: `Source::Hdtv` is discriminant 0, so casting the enum
/// to `u8` scored HDTV identically to an unknown/missing source.
fn source_tier(source: Option<Source>) -> f32 {
    match source {
        Some(Source::Hdtv) => 1.0,
        Some(Source::WebRip) => 2.0,
        Some(Source::WebDl) => 3.0,
        Some(Source::BluRay) => 4.0,
        Some(Source::Remux) => 5.0,
        None => 0.0,
    }
}

/// Same reason as `source_tier`: `Codec::H264` is discriminant 0.
fn codec_tier(codec: Option<Codec>) -> f32 {
    match codec {
        Some(Codec::H264) => 1.0,
        Some(Codec::Hevc) => 2.0,
        Some(Codec::Av1) => 3.0,
        None => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser;

    #[test]
    fn av1_outscores_hevc_outscores_h264_all_else_equal() {
        let profile = QualityProfile::default_tv();
        let av1 = parser::parse("Show S01E01 1080p WEB-DL AV1");
        let hevc = parser::parse("Show S01E01 1080p WEB-DL HEVC");
        let h264 = parser::parse("Show S01E01 1080p WEB-DL H264");

        let s_av1 = score(&av1, 50, false, &profile);
        let s_hevc = score(&hevc, 50, false, &profile);
        let s_h264 = score(&h264, 50, false, &profile);

        assert!(s_av1 > s_hevc);
        assert!(s_hevc > s_h264);
    }

    #[test]
    fn remux_outscores_webrip_all_else_equal() {
        let profile = QualityProfile::default_movie();
        let remux = parser::parse("Movie 2024 2160p Remux H264");
        let webrip = parser::parse("Movie 2024 2160p WEBRip H264");
        assert!(score(&remux, 50, false, &profile) > score(&webrip, 50, false, &profile));
    }

    #[test]
    fn more_seeders_scores_higher_but_with_diminishing_returns() {
        let profile = QualityProfile::default_tv();
        let parsed = parser::parse("Show S01E01 1080p WEB-DL H264");

        let low = score(&parsed, 5, false, &profile);
        let mid = score(&parsed, 50, false, &profile);
        let high = score(&parsed, 4000, false, &profile);

        assert!(mid > low);
        assert!(high > mid);
        // Diminishing returns on a log scale: the *same absolute* jump of
        // +45 seeders matters far more starting from 5 than starting from
        // 4000 (equal-ratio jumps like 5->50 vs 400->4000 are a different,
        // roughly-equal-delta comparison; not what's being tested here).
        let low_plus_45 = score(&parsed, 50, false, &profile) - low;
        let high_plus_45 = score(&parsed, 4045, false, &profile) - high;
        assert!(low_plus_45 > high_plus_45);
    }

    #[test]
    fn hdr_bonus_applies_to_movies_not_tv() {
        let parsed = parser::parse("Title 2024 2160p BluRay H264");
        let movie_profile = QualityProfile::default_movie();
        let tv_profile = QualityProfile::default_tv();

        let movie_with_hdr = score(&parsed, 50, true, &movie_profile);
        let movie_without_hdr = score(&parsed, 50, false, &movie_profile);
        assert!(movie_with_hdr > movie_without_hdr);

        let tv_with_hdr = score(&parsed, 50, true, &tv_profile);
        let tv_without_hdr = score(&parsed, 50, false, &tv_profile);
        assert_eq!(
            tv_with_hdr, tv_without_hdr,
            "HDR must not affect TV/anime scoring"
        );
    }

    #[test]
    fn ten_bit_and_mkv_and_repack_each_add_a_bonus() {
        let profile = QualityProfile::default_tv();
        let base = parser::parse("Show S01E01 1080p WEB-DL H264");
        let ten_bit = parser::parse("Show S01E01 1080p WEB-DL H264 10bit");
        let mkv = parser::parse("Show S01E01 1080p WEB-DL H264.mkv");
        let repack = parser::parse("Show S01E01 1080p WEB-DL H264 REPACK");

        let base_score = score(&base, 50, false, &profile);
        assert!(score(&ten_bit, 50, false, &profile) > base_score);
        assert!(score(&mkv, 50, false, &profile) > base_score);
        assert!(score(&repack, 50, false, &profile) > base_score);
    }

    #[test]
    fn higher_resolution_outscores_lower_all_else_equal() {
        // The real scenario this guards: SubsPlease et al. publish 480p,
        // 720p, and 1080p of the same episode within the same feed
        // window; without a resolution term, these scored identically
        // apart from seeders, letting a later lower-res duplicate outscore
        // (and overwrite at import) an already-grabbed 1080p file.
        let profile = QualityProfile::default_tv();
        let p1080 = parser::parse("[SubsPlease] Show - 01 (1080p) [ABCD1234].mkv");
        let p720 = parser::parse("[SubsPlease] Show - 01 (720p) [ABCD1234].mkv");
        let p480 = parser::parse("[SubsPlease] Show - 01 (480p) [ABCD1234].mkv");

        let s1080 = score(&p1080, 50, false, &profile);
        let s720 = score(&p720, 50, false, &profile);
        let s480 = score(&p480, 50, false, &profile);

        assert!(s1080 > s720);
        assert!(s720 > s480);
    }

    #[test]
    fn reproduces_the_arr16_score_gap_between_the_feed_pair() {
        // The recorded production grab scored 13.484907: 11 seeders,
        // WEB-DL (x3), AVC/H264 (x2), no resolution credit for 480p. With
        // the same seeders the 1080p release scores exactly 6 higher,
        // more than the default 5.0 upgrade_min_score_gain.
        let profile = QualityProfile::default_tv();
        let p1080 = parser::parse(
            "[Erai-raws] Dragon Ball Super: Beerus - 03 [1080p CR WEB-DL AVC AAC][A567B1A4]",
        );
        let p480 = parser::parse(
            "[Erai-raws] Dragon Ball Super: Beerus - 03 [480p CR WEB-DL AVC AAC][A567B1A4]",
        );
        let s480 = score(&p480, 11, false, &profile);
        let s1080 = score(&p1080, 11, false, &profile);
        assert!((s480 - 13.484_907).abs() < 0.000_1, "got {s480}");
        assert!((s1080 - s480 - 6.0).abs() < 0.000_1);
    }

    #[test]
    fn quality_rank_orders_the_real_480p_1080p_feed_pair() {
        // The exact release pair from ARR-16: the 1080p WEB-DL was
        // published first, the 480p CR WEB-DL one minute later, so the
        // feed lists the 480p first. Ranking must put the 1080p ahead of
        // it regardless of arrival order.
        let p1080 = parser::parse(
            "[Erai-raws] Dragon Ball Super: Beerus - 03 [1080p CR WEB-DL AVC AAC][A567B1A4]",
        );
        let p480 = parser::parse(
            "[Erai-raws] Dragon Ball Super: Beerus - 03 [480p CR WEB-DL AVC AAC][A567B1A4]",
        );
        assert_eq!(p1080.resolution, Some(1080));
        assert_eq!(p480.resolution, Some(480));
        assert!(quality_rank(&p1080) > quality_rank(&p480));
    }

    #[test]
    fn quality_rank_breaks_ties_by_source_codec_then_repack() {
        let bluray = parser::parse("Show S01E01 1080p BluRay H264");
        let webdl = parser::parse("Show S01E01 1080p WEB-DL H264");
        assert!(quality_rank(&bluray) > quality_rank(&webdl));

        let hevc = parser::parse("Show S01E01 1080p WEB-DL HEVC");
        assert!(quality_rank(&hevc) > quality_rank(&webdl));

        let repack = parser::parse("Show S01E01 1080p WEB-DL H264 REPACK");
        assert!(quality_rank(&repack) > quality_rank(&webdl));
    }

    #[test]
    fn quality_rank_does_not_treat_an_unknown_resolution_as_1080p() {
        let unknown = parser::parse("Some.Show.Without.Resolution");
        let p1080 = parser::parse("Show S01E01 1080p WEB-DL H264");
        assert_eq!(unknown.resolution, None);
        assert!(quality_rank(&p1080) > quality_rank(&unknown));
    }

    #[test]
    fn dub_outranks_the_same_release_without_it() {
        let profile = QualityProfile::default_tv();
        let sub = parser::parse("Show S01E01 1080p WEB-DL H264 (Multi-Subs)");
        let dub = parser::parse("Show S01E01 1080p WEB-DL H264 (Dual-Audio, Multi-Subs)");
        assert!(!sub.has_dub);
        assert!(dub.has_dub);
        assert!(quality_rank(&dub) > quality_rank(&sub));
        assert!(score(&dub, 10, false, &profile) > score(&sub, 10, false, &profile));
    }

    #[test]
    fn dub_outranks_a_repack_sub_at_equal_video_quality() {
        // A repack flag on the owned sub says the old encode was fixed, not
        // that it is better than a dub: the dub upgrade guard must let the
        // dub supersede it (ARR-33 follow-up).
        let repack = parser::parse("Show S01E01 1080p WEB-DL H264 REPACK");
        let dub = parser::parse("Show S01E01 1080p WEB-DL H264 (Dual-Audio)");
        assert!(quality_rank(&dub) > quality_rank(&repack));
    }

    #[test]
    fn dub_bonus_never_beats_a_higher_video_tier() {
        // The dub bonus is a tie-breaker, not a reason to take 720p over
        // 1080p: resolution is still the first axis in both score and rank.
        let profile = QualityProfile::default_tv();
        let sub_1080 = parser::parse("Show S01E01 1080p WEB-DL H264");
        let dub_720 = parser::parse("Show S01E01 720p WEB-DL H264 (Dual-Audio)");
        assert!(score(&sub_1080, 10, false, &profile) > score(&dub_720, 10, false, &profile));
        assert!(quality_rank(&sub_1080) > quality_rank(&dub_720));
    }

    #[test]
    fn hdtv_h264_scores_strictly_above_a_release_with_no_source_or_codec() {
        let profile = QualityProfile::default_tv();
        let known = parser::parse("Show S01E01 1080p HDTV H264");
        let unknown = parser::parse("Show S01E01 1080p");
        assert!(known.source.is_some());
        assert!(known.codec.is_some());
        assert!(unknown.source.is_none());
        assert!(unknown.codec.is_none());
        assert!(score(&known, 50, false, &profile) > score(&unknown, 50, false, &profile));
    }

    #[test]
    fn remux_av1_scores_above_hdtv_h264() {
        let profile = QualityProfile::default_movie();
        let remux_av1 = parser::parse("Movie 2024 2160p Remux AV1");
        let hdtv_h264 = parser::parse("Movie 2024 2160p HDTV H264");
        assert!(score(&remux_av1, 50, false, &profile) > score(&hdtv_h264, 50, false, &profile));
    }

    #[test]
    fn parsed_hdr_movie_scores_higher_than_the_same_release_without_hdr() {
        let profile = QualityProfile::default_movie();
        let hdr = parser::parse("Movie.2024.2160p.BluRay.HDR.H264");
        let sdr = parser::parse("Movie.2024.2160p.BluRay.H264");
        assert!(hdr.has_hdr);
        assert!(!sdr.has_hdr);
        assert!(score(&hdr, 50, hdr.has_hdr, &profile) > score(&sdr, 50, sdr.has_hdr, &profile));
    }

    #[test]
    fn allowlisted_group_scores_higher_than_unlisted() {
        let mut profile = QualityProfile::default_tv();
        profile.group_allowlist.push("SubsPlease".to_string());

        let allowlisted = parser::parse("[SubsPlease] Show - 01 [1080p]");
        let unlisted = parser::parse("[RandomGroup] Show - 01 [1080p]");

        assert!(score(&allowlisted, 50, false, &profile) > score(&unlisted, 50, false, &profile));
    }
}
