//! Tests for 10-bit SDR/HDR color negotiation and DSCP tagging.

use super::*;

/// A client's ten-bit request after RTSP, as `from_sdp` leaves it.
fn ten_bit_request() -> Negotiated {
    Negotiated {
        hdr: true,
        ..Default::default()
    }
}
/// What the launch asked for, then what RTSP negotiated, as the host applies them.
fn negotiate_color(mut stream: Negotiated, sdr_requested: bool, config: &Config) -> Negotiated {
    infer_sdr_10bit(&mut stream, sdr_requested);
    apply_color(&mut stream, config);
    stream
}
#[test]
fn a_ten_bit_request_with_hdr_mode_zero_is_ten_bit_sdr() {
    let mut stream = ten_bit_request();
    assert!(infer_sdr_10bit(&mut stream, true));
    assert!(stream.sdr_10bit && !stream.hdr && stream.ten_bit());
    // `apply_color` after the inference keeps what it inferred, under the
    // default config and with the host option on.
    for config in [
        Config::default(),
        Config::parse("prefer_sdr_10bit=true\n").unwrap(),
    ] {
        let stream = negotiate_color(ten_bit_request(), true, &config);
        assert!(stream.sdr_10bit && !stream.hdr && stream.ten_bit());
    }
    // And the inference is idempotent.
    let mut again = stream.clone();
    assert!(!infer_sdr_10bit(&mut again, true));
    assert!(again.sdr_10bit && !again.hdr);
}
#[test]
fn a_ten_bit_request_without_hdr_mode_zero_stays_hdr() {
    let stream = negotiate_color(ten_bit_request(), false, &Config::default());
    assert!(stream.hdr && !stream.sdr_10bit);
    assert!(!infer_sdr_10bit(&mut ten_bit_request(), false));
}
#[test]
fn prefer_sdr_10bit_still_turns_an_hdr_launch_into_ten_bit_sdr() {
    let config = Config::parse("prefer_sdr_10bit=true\n").unwrap();
    let stream = negotiate_color(ten_bit_request(), false, &config);
    assert!(stream.sdr_10bit && !stream.hdr);
}
#[test]
fn an_hdr_launch_stays_hdr_while_rtx_hdr_converts_it() {
    let mut config = Config::parse(
        "prefer_sdr_10bit=true
rtx_hdr=true
",
    )
    .unwrap();
    config
        .values
        .insert(crate::nvidia_enhance::marker("rtx_hdr"), "true".into());
    // Chosen on a host that does not offer it: ten-bit SDR as before.
    let stream = negotiate_color(ten_bit_request(), false, &config);
    assert!(stream.sdr_10bit && !stream.hdr);
    config.values.insert(
        crate::nvidia_enhance::OFFERED_KEY.into(),
        crate::nvidia_enhance::RTX_HDR.to_string(),
    );
    let stream = negotiate_color(ten_bit_request(), false, &config);
    assert!(stream.hdr && !stream.sdr_10bit);
}
#[test]
fn a_stream_turned_into_ten_bit_sdr_drops_its_hdr_format_pick() {
    // An HDR10+ pick the host offered, from a client the host streams as
    // ten-bit SDR: by `prefer_sdr_10bit`, or by `hdrMode=0` at launch.
    let request = Negotiated::from_sdp(
        b"a=x-nv-video[0].dynamicRangeMode:1\na=x-nv-vqos[0].bitStreamFormat:1\na=x-rl-video[0].hdrFormat:2\n",
    )
    .unwrap();
    let offered = crate::extensions::Offered {
        hdr_formats: rubylight_protocol::hdr::ALL,
        ..crate::extensions::Offered::NONE
    };
    offered.check_announce(&request).unwrap();
    let prefer = Config::parse("prefer_sdr_10bit=true\n").unwrap();
    for (sdr_requested, config) in [(true, Config::default()), (false, prefer)] {
        let stream = negotiate_color(request.clone(), sdr_requested, &config);
        assert!(stream.sdr_10bit && !stream.hdr);
        assert_eq!(stream.hdr_format, 0);
        // What is streamed is still something the host offered.
        offered.check_announce(&stream).unwrap();
        stream.validate().unwrap();
    }
    // An HDR stream keeps its pick.
    let stream = negotiate_color(request.clone(), false, &Config::default());
    assert!(stream.hdr && stream.hdr_format == 2);
}
#[test]
fn a_packed_stream_drops_dolby_vision_loudly_and_streams_hdr10() {
    use rubylight_protocol::hdr;
    let offered = crate::extensions::Offered {
        hdr_formats: crate::extensions::hdr_offer(0x200, true, true),
        ..crate::extensions::Offered::NONE
    };
    let request = |packed: bool, format: u8| {
        let packing = if packed {
            "a=x-rl-video[0].chromaPacking:1\n"
        } else {
            ""
        };
        Negotiated::from_sdp(
            format!(
                "a=x-nv-video[0].dynamicRangeMode:1\na=x-nv-vqos[0].bitStreamFormat:1\n{packing}a=x-rl-video[0].hdrFormat:{format}\n"
            )
            .as_bytes(),
        )
        .unwrap()
    };
    let warnings = crate::TestWarnings::default();
    let mut packed = request(true, hdr::DV_81);
    offered.check_announce(&packed).unwrap();
    assert!(packed_drops_dolby_vision(&mut packed, &warnings));
    // HDR10, which HDR10+ rides on, and what is streamed was offered.
    assert!(packed.hdr && packed.hdr_format == 0);
    assert_eq!(crate::dovi::negotiated(&packed), None);
    offered.check_announce(&packed).unwrap();
    let shown = warnings.snapshot();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].code, "hdr_dolby_vision");
    assert!(
        shown[0]
            .message
            .contains("unpacks the packed picture itself")
    );
    assert!(shown[0].message.contains("static HDR10 instead"));
    // A 4:2:0 stream keeps its pick, and the next stream clears the warning.
    let mut plain = request(false, hdr::DV_81);
    assert!(!packed_drops_dolby_vision(&mut plain, &warnings));
    assert_eq!(plain.hdr_format, hdr::DV_81);
    assert!(crate::dovi::negotiated(&plain).is_some());
    assert!(warnings.snapshot().is_empty());
    // A packed PQ pick is not Dolby Vision and stays.
    let mut pq = request(true, hdr::PQ);
    assert!(!packed_drops_dolby_vision(&mut pq, &warnings));
    assert_eq!(pq.hdr_format, hdr::PQ);
    // Packed 8.4 goes as Dolby Vision, to HDR10 rather than HLG.
    let mut p84 = request(true, hdr::DV_84);
    assert!(packed_drops_dolby_vision(&mut p84, &warnings));
    assert!(!packed_drops_hlg(&mut p84, &warnings));
    assert!(p84.hdr && p84.hdr_format == 0 && !p84.hlg());
}
#[test]
fn a_native_444_stream_drops_dolby_vision_loudly_and_streams_hdr10() {
    use rubylight_protocol::hdr;
    let offered = crate::extensions::Offered {
        hdr_formats: crate::extensions::hdr_offer(0x200, true, true),
        ..crate::extensions::Offered::NONE
    };
    let warnings = crate::TestWarnings::default();
    for format in [hdr::DV_81, hdr::DV_84] {
        let mut native = Negotiated::from_sdp(
            format!(
                "a=x-nv-video[0].dynamicRangeMode:1\na=x-nv-vqos[0].bitStreamFormat:1\na=x-ss-video[0].chromaSamplingType:1\na=x-rl-video[0].hdrFormat:{format}\n"
            )
            .as_bytes(),
        )
        .unwrap();
        assert!(native.yuv444 && native.chroma_packing == 0);
        offered.check_announce(&native).unwrap();
        assert!(packed_drops_dolby_vision(&mut native, &warnings));
        // Dolby Vision profile 8 is HEVC Main10 4:2:0; the HEVC Rext stream
        // carries static HDR10, which was offered.
        assert!(native.hdr && native.hdr_format == 0);
        assert_eq!(crate::dovi::negotiated(&native), None);
        offered.check_announce(&native).unwrap();
        let shown = warnings.snapshot();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].code, "hdr_dolby_vision");
        assert_eq!(shown[0].message, NATIVE_444_DOLBY_VISION);
    }
}
#[test]
fn a_dolby_vision_stream_gives_up_full_range_loudly_and_keeps_its_rpus() {
    use rubylight_protocol::hdr;
    let warnings = crate::TestWarnings::default();
    for (codec, format) in [(1, hdr::DV_81), (1, hdr::DV_84), (2, hdr::DV_101)] {
        let mut full = Negotiated::from_sdp(
            format!(
                "a=x-nv-video[0].dynamicRangeMode:1\na=x-nv-video[0].encoderCscMode:5\na=x-nv-vqos[0].bitStreamFormat:{codec}\na=x-rl-video[0].hdrFormat:{format}\n"
            )
            .as_bytes(),
        )
        .unwrap();
        assert!(full.full_range());
        // The client decodes it with its Dolby Vision decoder (nightjar#193).
        assert!(!packed_drops_dolby_vision(&mut full, &warnings));
        assert!(full.hdr && full.hdr_format == format);
        assert!(!full.full_range() && full.color_matrix() == 2);
        assert!(crate::dovi::negotiated(&full).is_some());
        let shown = warnings.snapshot();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].code, "hdr_dolby_vision");
        assert_eq!(shown[0].message, DOLBY_VISION_LIMITED_RANGE);
        // A limited-range pick clears the warning.
        assert!(!packed_drops_dolby_vision(&mut full, &warnings));
        assert!(warnings.snapshot().is_empty());
    }
    // Full range stays on an HDR stream that picked no Dolby Vision.
    let mut hdr10 = Negotiated::from_sdp(
        b"a=x-nv-video[0].dynamicRangeMode:1\na=x-nv-video[0].encoderCscMode:5\na=x-nv-vqos[0].bitStreamFormat:1\n",
    )
    .unwrap();
    assert!(!packed_drops_dolby_vision(&mut hdr10, &warnings));
    assert!(hdr10.full_range());
}
#[test]
fn only_a_consented_hevc_8_1_stream_stays_full_range() {
    use rubylight_protocol::hdr;
    let offered = crate::extensions::Offered {
        hdr_formats: crate::extensions::hdr_offer(0x2_0200, true, true),
        ..crate::extensions::Offered::NONE
    };
    let request = |codec: u8, format: u8, csc: u8, dynamic_range: u8, extra: &str| {
        Negotiated::from_sdp(
            format!(
                "a=x-nv-video[0].dynamicRangeMode:{dynamic_range}\na=x-nv-video[0].encoderCscMode:{csc}\na=x-nv-vqos[0].bitStreamFormat:{codec}\na=x-rl-video[0].hdrFormat:{format}\na=x-rl-video[0].dolbyVisionFullRange:1\n{extra}"
            )
            .as_bytes(),
        )
        .unwrap()
    };
    let warnings = crate::TestWarnings::default();
    let mut full = request(1, hdr::DV_81, 5, 1, "");
    assert!(full.dolby_vision_full_range);
    offered.check_announce(&full).unwrap();
    assert!(!packed_drops_dolby_vision(&mut full, &warnings));
    assert!(full.full_range() && full.dolby_vision_full_range);
    assert!(warnings.snapshot().is_empty());
    // Ten-bit SDR clears it, and HDR coming back restores it.
    let negotiated = full.clone();
    stream_sdr_10bit(&mut full);
    assert!(!full.dolby_vision_full_range);
    crate::hdr::restore_hdr(&mut full, &negotiated);
    assert!(full.dolby_vision_full_range && full.hdr_format == hdr::DV_81);
    // Not offered, or not HEVC 8.1 HDR full range: refused.
    let without = crate::extensions::Offered {
        hdr_formats: offered.hdr_formats & !hdr::DV_81_FULL_RANGE,
        ..offered
    };
    for (offered, stream) in [
        (without, request(1, hdr::DV_81, 5, 1, "")),
        (offered, request(1, hdr::DV_81, 4, 1, "")),
        (offered, request(1, hdr::DV_84, 5, 1, "")),
        (offered, request(2, hdr::DV_101, 5, 1, "")),
        (offered, request(1, 0, 5, 1, "")),
        (offered, request(1, 0, 5, 0, "")),
    ] {
        let error = offered.check_announce(&stream).unwrap_err().to_string();
        assert!(error.contains("dolbyVisionFullRange"), "{error}");
    }
    // 4:4:4 and packed lose Dolby Vision and the field with it.
    for extra in [
        "a=x-ss-video[0].chromaSamplingType:1\n",
        "a=x-rl-video[0].chromaPacking:1\n",
    ] {
        let mut dropped = request(1, hdr::DV_81, 5, 1, extra);
        assert!(packed_drops_dolby_vision(&mut dropped, &warnings));
        assert!(!dropped.dolby_vision_full_range && dropped.full_range());
    }
    // 8.4 and 10.1 are limited range whatever the field says.
    for (codec, format) in [(1, hdr::DV_84), (2, hdr::DV_101)] {
        let mut other = request(codec, format, 5, 1, "");
        assert!(!packed_drops_dolby_vision(&mut other, &warnings));
        assert!(!other.full_range() && !other.dolby_vision_full_range);
    }
}
#[test]
fn a_packed_stream_drops_hlg_loudly_and_streams_hdr10() {
    let offered = crate::extensions::Offered {
        hdr_formats: crate::extensions::hdr_offer(0x200, true, true),
        ..crate::extensions::Offered::NONE
    };
    let request = |packing: &str, codec: u8| {
        Negotiated::from_sdp(
            format!(
                "a=x-nv-video[0].dynamicRangeMode:1\na=x-nv-vqos[0].bitStreamFormat:{codec}\n{packing}a=x-rl-video[0].hdrFormat:2\n"
            )
            .as_bytes(),
        )
        .unwrap()
    };
    let warnings = crate::TestWarnings::default();
    for codec in [1, 2] {
        let mut packed = request("a=x-rl-video[0].chromaPacking:1\n", codec);
        offered.check_announce(&packed).unwrap();
        assert!(packed.hlg());
        assert!(!packed_drops_dolby_vision(&mut packed, &warnings));
        assert!(packed_drops_hlg(&mut packed, &warnings));
        assert!(packed.hdr && packed.hdr_format == 0 && !packed.hlg());
        offered.check_announce(&packed).unwrap();
        let shown = warnings.snapshot();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].code, "hdr_hlg");
        assert!(shown[0].message.contains("static HDR10 instead"));
        // A 4:2:0 stream keeps HLG, and clears the warning.
        let mut plain = request("", codec);
        assert!(!packed_drops_hlg(&mut plain, &warnings));
        assert!(plain.hlg());
        assert!(warnings.snapshot().is_empty());
    }
}
#[test]
fn an_eight_bit_request_is_neither_hdr_nor_ten_bit() {
    let config = Config::parse("prefer_sdr_10bit=true\n").unwrap();
    for sdr_requested in [false, true] {
        let mut stream = Negotiated::default();
        assert!(!infer_sdr_10bit(&mut stream, sdr_requested));
        let stream = negotiate_color(stream, sdr_requested, &config);
        assert!(!stream.hdr && !stream.sdr_10bit && !stream.ten_bit());
    }
}

#[test]
fn dscp_tagging_off_turns_off_what_the_device_asked_for() {
    let mut stream = artemis_announce(60);
    stream.video_qos = true;
    stream.audio_qos = true;
    apply(&mut stream, 60_000, &Config::parse("").unwrap());
    assert!(stream.video_qos && stream.audio_qos, "on by default");
    apply(
        &mut stream,
        60_000,
        &Config::parse(
            "dscp_tagging=true
",
        )
        .unwrap(),
    );
    assert!(stream.video_qos && stream.audio_qos);
    apply(
        &mut stream,
        60_000,
        &Config::parse(
            "dscp_tagging=false
",
        )
        .unwrap(),
    );
    assert!(!stream.video_qos && !stream.audio_qos);
    // On never turns on what a remote device did not ask for.
    let mut remote = artemis_announce(60);
    remote.video_qos = false;
    remote.audio_qos = false;
    apply_dscp(
        &mut remote,
        &Config::parse(
            "dscp_tagging=true
",
        )
        .unwrap(),
    );
    assert!(!remote.video_qos && !remote.audio_qos);
}
