//! Encoder backend selection, keyframe cap scaling, and AMF rate/quality policy tests.

use super::*;

mod slicing_and_ltr;

/// #59 rc.4 run 1's cap, and two nominal 219.5 Mbps frames at 100 FPS.
const TARGET: u64 = 1_166_893;
const TWO_FRAMES: u64 = 548_750;

#[test]
fn a_keyframe_cap_scale_is_inert_while_keyframes_keep_to_the_cap() {
    let mut scale = KeyframeCapScale::default();
    for target in [50_000, 300_000, TARGET, 4_000_000] {
        for share in [0.1, 0.5, 0.9, 1.0, 1.1] {
            let bytes = (target as f64 * share) as u64;
            scale.observe(bytes, target, target);
            assert_eq!(scale.scale(), 1.);
            assert_eq!(scale.apply(target, TWO_FRAMES.min(target)), target);
            assert_eq!(scale.apply(target, TWO_FRAMES), target);
        }
    }
    // Nothing to learn without a target or a cap the driver held.
    scale.observe(5_000_000, 0, TARGET);
    scale.observe(5_000_000, TARGET, 0);
    assert_eq!(scale.scale(), 1.);
}

#[test]
fn a_proportional_overshoot_lands_within_the_cap_in_two_keyframes() {
    let mut scale = KeyframeCapScale::default();
    let mut keyframes = 0;
    loop {
        let written = scale.apply(TARGET, TWO_FRAMES);
        let bytes = (written as f64 * 1.64) as u64;
        keyframes += 1;
        if bytes as f64 <= 1.1 * TARGET as f64 {
            break;
        }
        assert!(keyframes < 3, "still {bytes} B after {keyframes} keyframes");
        scale.observe(bytes, TARGET, written);
    }
    assert!(keyframes <= 2, "{keyframes}");
    assert!(
        (scale.scale() - 1. / 1.64).abs() < 1e-3,
        "{}",
        scale.scale()
    );
}

#[test]
fn a_large_overshoot_floors_the_scale_and_the_cap_at_two_frames() {
    let mut scale = KeyframeCapScale::default();
    scale.observe(4 * TARGET, TARGET, TARGET);
    assert_eq!(scale.scale(), KeyframeCapScale::FLOOR);
    assert_eq!(scale.apply(TARGET, TWO_FRAMES), 583_447);
    // Two frames above the scaled cap hold it there; a target under two
    // frames is not raised.
    assert_eq!(scale.apply(TARGET, 700_000), 700_000);
    assert_eq!(scale.apply(400_000, 700_000), 400_000);
}

#[test]
fn a_cap_the_driver_ignores_for_keyframes_returns_the_scale_to_one_for_good() {
    // RX 9070 XT: keyframes come out the same size whatever the cap.
    let mut scale = KeyframeCapScale::default();
    assert_eq!(scale.observe(1_908_217, TARGET, TARGET), None);
    assert!(scale.scale() < 0.62);
    let written = scale.apply(TARGET, TWO_FRAMES);
    let (lowered, now) = scale.observe(1_908_217, TARGET, written).unwrap();
    assert!(
        (lowered - 1.635).abs() < 1e-3 && lowered == now,
        "{lowered} {now}"
    );
    assert_eq!(scale.scale(), 1.);
    assert_eq!(scale.apply(TARGET, TWO_FRAMES), TARGET);
    // Inter frames are not held under the target again, and the switch
    // is reported once.
    for bytes in [1_908_217, 4 * TARGET, TARGET, TARGET / 2] {
        assert_eq!(scale.observe(bytes, TARGET, TARGET), None);
        assert_eq!(scale.scale(), 1.);
    }
    // A lower cap that shrank the keyframe, if not enough, lowers it more.
    let mut scale = KeyframeCapScale::default();
    scale.observe(3 * TARGET / 2, TARGET, TARGET);
    let first = scale.scale();
    let written = scale.apply(TARGET, TWO_FRAMES);
    scale.observe(13 * TARGET / 10, TARGET, written);
    assert!(scale.scale() < first, "{} {first}", scale.scale());

    // Once clamped by `two_frames` (`700_000 > 0.5 * TARGET`), repeated shrunk
    // keyframes that still exceed 1.1x target — even as ABR/FEC steps `target`
    // and `two_frames` down — stay held at the floor instead of falsely tripping
    // `ignored` from raw `written` bytes shrinking with `target`.
    let high_two_frames = 700_000u64;
    let mut floored = KeyframeCapScale::default();
    assert_eq!(floored.observe(18 * TARGET / 10, TARGET, TARGET), None);
    let mid_written = floored.apply(TARGET, high_two_frames);
    assert_eq!(mid_written, high_two_frames);
    assert_eq!(floored.observe(13 * TARGET / 10, TARGET, mid_written), None);
    assert_eq!(floored.scale(), KeyframeCapScale::FLOOR);
    for pct in [100u64, 98, 95, 85] {
        let stepped_target = TARGET * pct / 100;
        let stepped_floor = high_two_frames * pct / 100;
        let floor_written = floored.apply(stepped_target, stepped_floor);
        assert_eq!(
            floored.observe(14 * stepped_target / 10, stepped_target, floor_written),
            None
        );
        assert_eq!(floored.scale(), KeyframeCapScale::FLOOR);
    }
}

#[test]
fn a_keyframe_cap_scale_relaxes_back_once_keyframes_keep_to_the_lower_cap() {
    let mut scale = KeyframeCapScale::default();
    scale.observe(1_908_217, TARGET, TARGET);
    let lowered = scale.scale();
    assert!(lowered < 0.62);
    // Small keyframes say nothing about the cap: it holds.
    let written = scale.apply(TARGET, TWO_FRAMES);
    scale.observe(written / 3, TARGET, written);
    assert_eq!(scale.scale(), lowered);
    // Keyframes as large as the lower cap allows, and no larger.
    let mut keyframes = 0;
    while scale.scale() < 1. {
        let written = scale.apply(TARGET, TWO_FRAMES);
        scale.observe(written, TARGET, written);
        keyframes += 1;
        assert!(keyframes <= 5, "scale {} after {keyframes}", scale.scale());
    }
    assert_eq!(scale.apply(TARGET, TWO_FRAMES), TARGET);
}

#[test]
fn only_an_automatic_cap_in_frame_mode_is_scaled() {
    let mut scale = KeyframeCapScale::default();
    scale.observe(1_908_217, TARGET, TARGET);
    let scaled = scale.apply(TARGET, TWO_FRAMES);
    assert!(scaled < TARGET);
    assert_eq!(
        keyframe_cap_bytes(true, 0, &scale, TARGET, TWO_FRAMES),
        scaled
    );
    // An explicit amd_max_frame_size, and slice delivery, keep the target.
    assert_eq!(
        keyframe_cap_bytes(false, 0, &scale, TARGET, TWO_FRAMES),
        TARGET
    );
    assert_eq!(
        keyframe_cap_bytes(true, 2, &scale, TARGET, TWO_FRAMES),
        TARGET
    );
}

#[test]
fn the_probe_accepts_amf_nvenc_qsv_and_auto_and_rejects_any_other_encoder() {
    assert!(super::probe_option("amf").is_ok());
    assert!(super::probe_option("nvenc").is_ok());
    assert!(super::probe_option("qsv").is_ok());
    assert!(super::probe_option("auto").is_ok());
    for other in ["software", "amdvce", "quicksync", ""] {
        let error = super::probe_option(other).unwrap_err().to_string();
        assert!(error.contains("AMF, NVENC or QSV"), "{other}: {error}");
    }
}

#[test]
fn quick_sync_offers_only_hdr_formats_it_can_write() {
    use rubylight_protocol::hdr;
    for backend in ["qsv", "", "amf", "nvenc"] {
        let dv = writes_dolby_vision(backend);
        assert_eq!(dv, matches!(backend, "nvenc" | "amf"));
        let offer = crate::extensions::hdr_offer(0x200 | 0x2_0000, true, dv);
        assert_eq!(offer & hdr::DOLBY_VISION != 0, dv);
        for hdr_format in [hdr::PQ, hdr::HLG, hdr::DV_81, hdr::DV_84, hdr::DV_101] {
            let stream = Negotiated {
                hdr_format,
                ..Default::default()
            };
            assert_eq!(check_hdr(backend, &stream).is_ok(), offer & hdr_format != 0);
        }
    }
}

#[test]
fn quoted_settings_preserve_the_requested_vendor_after_config_parsing() {
    for (name, vendor, backend, other) in [
        ("qsv", 0x8086, "qsv", 0x1002),
        ("quicksync", 0x8086, "qsv", 0x10de),
        ("nvenc", 0x10de, "nvenc", 0x8086),
        ("amf", 0x1002, "amf", 0x8086),
    ] {
        let config = Config::parse(&format!("encoder = \"{name}\"\n")).unwrap();
        let raw = config.get("encoder", "auto");
        assert_eq!(super::backend(raw, vendor, "selected").unwrap(), backend);
        assert!(super::backend(raw, other, "mismatched").is_err());
    }
}

#[test]
fn automatic_encodes_with_the_gpus_own_encoder_and_a_mismatch_is_refused() {
    for setting in ["", "auto", "pyrowave", "amdvce"] {
        assert_eq!(super::backend(setting, 0x1002, "Radeon").unwrap(), "amf");
    }
    for setting in ["", "auto", "nvenc", "nvenc_legacy"] {
        assert_eq!(super::backend(setting, 0x10de, "GeForce").unwrap(), "nvenc");
    }
    for setting in ["", "auto", "qsv", "quicksync"] {
        assert_eq!(super::backend(setting, 0x8086, "Intel Arc").unwrap(), "qsv");
    }
    let amd = super::backend("nvenc", 0x1002, "AMD Radeon RX 7900 XT")
        .unwrap_err()
        .to_string();
    assert!(amd.contains("asks for NVIDIA NVENC"), "{amd}");
    assert!(
        amd.contains("AMD Radeon RX 7900 XT encodes with AMD AMF"),
        "{amd}"
    );
    assert!(amd.contains("Set the encoder to Automatic"), "{amd}");
    let amd_qsv = super::backend("qsv", 0x1002, "AMD Radeon RX 7900 XT")
        .unwrap_err()
        .to_string();
    assert!(
        amd_qsv.contains("asks for Intel Quick Sync") && amd_qsv.contains("encodes with AMD AMF"),
        "{amd_qsv}"
    );
    let nvidia = super::backend("amf", 0x10de, "NVIDIA GeForce RTX 4070")
        .unwrap_err()
        .to_string();
    assert!(
        nvidia.contains("NVIDIA GeForce RTX 4070 encodes with NVIDIA NVENC"),
        "{nvidia}"
    );
    let nvidia_qsv = super::backend("qsv", 0x10de, "NVIDIA GeForce RTX 4070")
        .unwrap_err()
        .to_string();
    assert!(
        nvidia_qsv.contains("asks for Intel Quick Sync")
            && nvidia_qsv.contains("NVIDIA GeForce RTX 4070 encodes with NVIDIA NVENC"),
        "{nvidia_qsv}"
    );
    let intel = super::backend("nvenc", 0x8086, "Intel Arc A770")
        .unwrap_err()
        .to_string();
    assert!(
        intel.contains("asks for NVIDIA NVENC")
            && intel.contains("Intel Arc A770 encodes with Intel Quick Sync"),
        "{intel}"
    );
    let intel_amf = super::backend("amf", 0x8086, "Intel Arc A770")
        .unwrap_err()
        .to_string();
    assert!(
        intel_amf.contains("asks for AMD AMF")
            && intel_amf.contains("encodes with Intel Quick Sync"),
        "{intel_amf}"
    );
    let unsupported = super::backend("auto", 0x15ad, "VMware SVGA 3D")
        .unwrap_err()
        .to_string();
    assert!(
        unsupported.contains("not an AMD, NVIDIA or Intel"),
        "{unsupported}"
    );
}

#[test]
fn amf_preanalysis_and_quality_rc_require_eight_bit_sdr() {
    for codec in 0..=2 {
        for (hdr, sdr_10bit) in [(false, false), (true, false), (false, true)] {
            for (rc, value) in [("vbr_peak", 2), ("qvbr", 4), ("hqvbr", 5), ("hqcbr", 6)] {
                for pa in [false, true] {
                    let config =
                        Config::parse(&format!("amd_rc={rc}\namd_preanalysis={pa}")).unwrap();
                    let stream = Negotiated {
                        codec,
                        hdr,
                        sdr_10bit,
                        ..Default::default()
                    };
                    let properties = amf(&config, &stream).unwrap();
                    let expected_pa = !stream.ten_bit() && (pa || value >= 4);
                    let expected_rc = if stream.ten_bit() && value >= 4 {
                        2
                    } else {
                        value
                    };
                    assert!(
                        properties
                            .iter()
                            .any(|p| p.name.ends_with("RateControlMethod")
                                && p.value == Value::Integer(expected_rc))
                    );
                    assert!(
                        properties
                            .iter()
                            .any(|p| p.name.ends_with("EnablePreAnalysis")
                                && p.value == Value::Boolean(expected_pa)
                                && p.required == expected_pa)
                    );
                    assert_eq!(
                        properties
                            .iter()
                            .any(|p| p.name == "PALookAheadBufferDepth"),
                        expected_pa
                    );
                }
            }
        }
    }
}
#[test]
fn amf_default_policy_disables_preanalysis_without_setting_lookahead() {
    // Full ordered policy, including requiredness, for SDR, HDR and ten-bit SDR.
    for (codec, expected) in [
        (
            0,
            "Usage=Integer(1):true\nQualityPreset=Integer(1):true\nRateControlMethod=Integer(3):false\nEnablePreAnalysis=Boolean(false):false\nEnableVBAQ=Boolean(false):true\nEnforceHRD=Boolean(false):false\nRateControlSkipFrameEnable=Boolean(false):false\nProfile=Integer(100):true\nBPicturesPattern=Integer(0):false\n",
        ),
        (
            1,
            "HevcUsage=Integer(1):true\nHevcQualityPreset=Integer(10):true\nHevcRateControlMethod=Integer(1):false\nHevcEnablePreAnalysis=Boolean(false):false\nHevcEnableVBAQ=Boolean(true):true\nHevcEnforceHRD=Boolean(false):false\nHevcRateControlSkipFrameEnable=Boolean(false):false\n",
        ),
        (
            2,
            "Av1Usage=Integer(2):true\nAv1QualityPreset=Integer(100):true\nAv1RateControlMethod=Integer(1):false\nAv1EnablePreAnalysis=Boolean(false):false\nAv1AQMode=Integer(1):true\nAv1EnforceHRD=Boolean(false):false\nAv1RateControlSkipFrameEnable=Boolean(false):false\nAv1BPicturesPattern=Integer(0):false\n",
        ),
    ] {
        for (hdr, sdr_10bit) in [(false, false), (true, false), (false, true)] {
            let stream = Negotiated {
                codec,
                hdr,
                sdr_10bit,
                ..Default::default()
            };
            let actual: String = amf(&Config::default(), &stream)
                .unwrap()
                .iter()
                .map(|p| format!("{}={:?}:{}\n", p.name, p.value, p.required))
                .collect();
            assert_eq!(actual.as_bytes(), expected.as_bytes());
        }
    }
}
#[test]
fn amf_disables_b_frames_only_for_codecs_with_a_b_picture_pattern() {
    for (codec, expected) in [
        (0, Some("BPicturesPattern")),
        (1, None),
        (2, Some("Av1BPicturesPattern")),
    ] {
        let stream = Negotiated {
            codec,
            ..Default::default()
        };
        let properties = amf(&Config::default(), &stream).unwrap();
        let patterns: Vec<_> = properties
            .iter()
            .filter(|property| property.name.ends_with("BPicturesPattern"))
            .map(|property| {
                assert_eq!(property.value, Value::Integer(0));
                assert!(!property.required);
                property.name.as_str()
            })
            .collect();
        assert_eq!(patterns, expected.into_iter().collect::<Vec<_>>());
    }
}
#[test]
fn amf_rate_limits_default_to_two_frames_preserve_opt_out_and_use_codec_bits() {
    for (codec, prefix, cap) in [
        (0, "", "MaxAUSize"),
        (1, "Hevc", "MaxAUSize"),
        (2, "Av1", "MaxCompressedFrameSize"),
    ] {
        let stream = Negotiated {
            codec,
            bitrate_kbps: 40_000,
            fps: 60,
            rate_millihz: 59_940,
            ..Default::default()
        };
        for text in [
            "",
            "stream_preset=balanced",
            "stream_preset=workstation",
            "amd_max_frame_size=   ",
            "amd_max_frame_size=auto",
            "amd_max_frame_size=\"AUTO\"",
            "amd_max_frame_size=2",
            "amd_max_frame_size=\" 2 \"",
        ] {
            let properties = amf_rate_control(&Config::parse(text).unwrap(), &stream).unwrap();
            assert_eq!(properties.len(), 1);
            assert_eq!(properties[0].name, format!("{prefix}{cap}"));
            assert_eq!(properties[0].value, Value::Integer(1_334_668));
            assert!(!properties[0].required);
        }
        for text in [
            "stream_preset=reference",
            "amd_max_frame_size=0",
            "amd_peak_bitrate_ratio=0\namd_vbv_buffer_frames=0\namd_max_frame_size=0",
        ] {
            assert!(
                amf_rate_control(&Config::parse(text).unwrap(), &stream)
                    .unwrap()
                    .is_empty()
            );
        }
        let latency = amf_rate_control(
            &Config::parse("stream_preset=lowest_latency").unwrap(),
            &stream,
        )
        .unwrap();
        assert_eq!(latency.len(), 1);
        assert_eq!(latency[0].name, format!("{prefix}{cap}"));
        assert_eq!(latency[0].value, Value::Integer(667_334));
        assert!(!latency[0].required);
        for (peak, vbv, cap_frames, expected) in [
            (1., 0.5, 1., [40_000_000, 333_667, 667_334]),
            (1.5, 1., 2., [60_000_000, 667_334, 1_334_668]),
            (2., 2., 4., [80_000_000, 1_334_668, 2_669_336]),
        ] {
            let config = Config::parse(&format!(
                    "amd_peak_bitrate_ratio={peak}\namd_vbv_buffer_frames={vbv}\namd_max_frame_size={cap_frames}"
                )).unwrap();
            let properties = amf_rate_control(&config, &stream).unwrap();
            for ((property, suffix), expected) in properties
                .iter()
                .zip(["PeakBitrate", "VBVBufferSize", cap])
                .zip(expected)
            {
                assert_eq!(property.name, format!("{prefix}{suffix}"));
                assert_eq!(property.value, Value::Integer(expected));
                assert_eq!(property.required, suffix != cap);
            }
        }
    }
}

#[test]
fn automatic_frame_caps_do_not_override_explicit_profiles() {
    for text in [
        "",
        "amd_max_frame_size=",
        "amd_max_frame_size=auto",
        "amd_max_frame_size=\"AUTO\"",
    ] {
        assert!(amf_frame_cap_automatic(&Config::parse(text).unwrap()));
    }
    for preset in ["lowest_latency", "reference", "workstation"] {
        let config = Config::parse(&format!("stream_preset={preset}")).unwrap();
        assert!(!amf_frame_cap_automatic(&config));
        let config =
            Config::parse(&format!("stream_preset={preset}\namd_max_frame_size=auto")).unwrap();
        assert!(amf_frame_cap_automatic(&config));
    }
    for value in ["0", "1", "2", "4", "8"] {
        assert!(!amf_frame_cap_automatic(
            &Config::parse(&format!("amd_max_frame_size={value}")).unwrap()
        ));
    }
}

#[test]
fn amf_rate_limits_reject_invalid_settings() {
    for (key, invalid) in [
        ("amd_peak_bitrate_ratio", "0.9"),
        ("amd_peak_bitrate_ratio", "2.1"),
        ("amd_vbv_buffer_frames", "0.4"),
        ("amd_vbv_buffer_frames", "2.1"),
        ("amd_max_frame_size", "0.5"),
        ("amd_max_frame_size", "8.1"),
    ] {
        for value in [invalid, "-1", "NaN", "inf", "invalid"] {
            let config = Config::parse(&format!("{key}={value}")).unwrap();
            assert!(amf_rate_control(&config, &Negotiated::default()).is_err());
        }
    }
}

#[test]
fn amf_split_frame_hint_follows_the_setting_and_the_engine_count() {
    let request = |text: &str, codec, instances, current| {
        amf_split_frame(&Config::parse(text).unwrap(), codec, instances, current).map(|property| {
            assert!(!property.required);
            (property.name, property.value)
        })
    };
    let on = |name: &str| Some((name.to_owned(), Value::Boolean(true)));
    let off = |name: &str| Some((name.to_owned(), Value::Boolean(false)));
    for (codec, name) in [
        (1, "HevcMultiHwInstanceEncode"),
        (2, "Av1MultiHwInstanceEncode"),
    ] {
        // Auto asks only where the driver left it off or cannot say.
        for text in ["", "amd_split_frame=auto\n"] {
            assert_eq!(request(text, codec, 2, Some(true)), None);
            assert_eq!(request(text, codec, 2, Some(false)), on(name));
            assert_eq!(request(text, codec, 2, None), on(name));
        }
        for current in [Some(true), Some(false), None] {
            assert_eq!(
                request("amd_split_frame=enabled\n", codec, 2, current),
                on(name)
            );
            assert_eq!(
                request("amd_split_frame=disabled\n", codec, 2, current),
                off(name)
            );
            // One engine, as the RX 9070 XT's HEVC, or no readable cap.
            for instances in [-1, 0, 1] {
                for text in [
                    "",
                    "amd_split_frame=enabled\n",
                    "amd_split_frame=disabled\n",
                ] {
                    assert_eq!(request(text, codec, instances, current), None);
                }
            }
        }
    }
    // H.264 has no multi-instance property.
    for text in [
        "",
        "amd_split_frame=enabled\n",
        "amd_split_frame=disabled\n",
    ] {
        assert_eq!(request(text, 0, 2, None), None);
    }
    assert_eq!(amf_multi_instance(0), None);
    assert_eq!(
        amf_multi_instance(1),
        Some(("HevcNumOfHwInstances", "HevcMultiHwInstanceEncode"))
    );
    assert_eq!(
        amf_multi_instance(2),
        Some(("Av1CapNumOfHwInstances", "Av1MultiHwInstanceEncode"))
    );
    // The encoder properties written for every stream never include it.
    for codec in 0..=2 {
        let stream = Negotiated {
            codec,
            ..Default::default()
        };
        let config = Config::parse("amd_split_frame=enabled\n").unwrap();
        assert!(
            !amf(&config, &stream)
                .unwrap()
                .iter()
                .any(|property| property.name.contains("MultiHwInstance"))
        );
    }
}
#[test]
fn imported_amd_nvidia_and_intel_encoder_names_select_their_encoder_and_others_automatically() {
    for name in [
        "amdvce",
        "amdvce_experimental",
        "amdvce_ffmpeg",
        "amdvce_legacy",
        "amf",
    ] {
        let config = Config::parse(&format!("encoder={name}\n")).unwrap();
        assert_eq!(canonical_name(config.get("encoder", "auto")), "amf");
        assert_eq!(config.get("encoder", "auto"), name);
    }
    for name in ["nvenc", "nvenc_experimental", "nvenc_legacy"] {
        let config = Config::parse(&format!("encoder={name}\n")).unwrap();
        assert_eq!(canonical_name(config.get("encoder", "auto")), "nvenc");
        assert_eq!(config.get("encoder", "auto"), name);
    }
    for name in ["quicksync", "qsv"] {
        assert_eq!(canonical_name(name), "qsv");
    }
    for name in ["", "auto", "qsv"] {
        assert_eq!(canonical_name(name), name);
    }
    for unusable in ["mediafoundation", "unknown", "pyrowave"] {
        assert_eq!(canonical_name(unusable), "auto");
    }
    // Linux encodes on the CPU where that is chosen, never by itself.
    let software = if cfg!(target_os = "linux") {
        "software"
    } else {
        "auto"
    };
    assert_eq!(canonical_name("software"), software);
}
#[test]
fn legacy_codec_specific_settings_and_auto_are_preserved() {
    let config = Config::parse("amd_usage=lowlatency\namd_quality=balanced\namd_rc=qvbr\namd_qvbr_quality_level=20\namd_vbaq=disabled\namd_av1_latency_mode=lowest\n").unwrap();
    let mut stream = Negotiated::default();
    let h264 = amf(&config, &stream).unwrap();
    assert!(
        h264.iter()
            .any(|p| p.name == "Usage" && p.value == Value::Integer(2))
    );
    assert!(
        h264.iter()
            .any(|p| p.name == "EnablePreAnalysis" && p.value == Value::Boolean(true))
    );
    stream.codec = 2;
    let av1 = amf(&config, &stream).unwrap();
    assert!(
        av1.iter()
            .any(|p| p.name == "Av1Usage" && p.value == Value::Integer(1))
    );
    assert!(
        av1.iter()
            .any(|p| p.name == "Av1AQMode" && p.value == Value::Integer(0))
    );
    assert!(
        h264.iter()
            .any(|p| p.name == "QualityPreset" && p.value == Value::Integer(0))
    );
    assert!(
        av1.iter()
            .any(|p| p.name == "Av1QualityPreset" && p.value == Value::Integer(70))
    );
    assert!(!h264.iter().any(|p| p.name == "LowLatencyInternal"));
    assert!(
        av1.iter().any(|p| p.name == "Av1EncodingLatencyMode"
            && p.value == Value::Integer(3)
            && p.required)
    );
    // Adaptive quantization defaults on for HEVC and AV1, off for H.264.
    for (codec, name, on) in [(0, "EnableVBAQ", false), (1, "HevcEnableVBAQ", true)] {
        stream.codec = codec;
        assert!(
            amf(&Config::default(), &stream)
                .unwrap()
                .iter()
                .any(|p| p.name == name && p.value == Value::Boolean(on))
        );
    }
    stream.codec = 2;
    assert!(
        amf(&Config::default(), &stream)
            .unwrap()
            .iter()
            .any(|p| p.name == "Av1AQMode" && p.value == Value::Integer(1))
    );
    let auto = amf(
        &Config::parse("amd_quality=auto\namd_vbaq=auto\n").unwrap(),
        &stream,
    )
    .unwrap();
    assert!(
        !auto
            .iter()
            .any(|p| p.name.ends_with("QualityPreset") || p.name == "Av1AQMode")
    );
    for codec in 0..=2 {
        stream.codec = codec;
        let cqp = amf(
            &Config::parse("amd_rc=cqp\namd_vbaq=auto").unwrap(),
            &stream,
        )
        .unwrap();
        let (name, off) = [
            ("EnableVBAQ", Value::Boolean(false)),
            ("HevcEnableVBAQ", Value::Boolean(false)),
            ("Av1AQMode", Value::Integer(0)),
        ][codec as usize];
        assert!(cqp.iter().any(|p| p.name == name && p.value == off));
        for (mode, expected) in [("high_quality", 4), ("lowlatency_high_quality", 5)] {
            let properties = amf(
                &Config::parse(&format!("amd_usage={mode}\n")).unwrap(),
                &stream,
            )
            .unwrap();
            assert!(
                properties
                    .iter()
                    .any(|p| p.name.ends_with("Usage") && p.value == Value::Integer(expected))
            );
        }
    }
}
#[test]
fn amf_rate_control_never_skips_a_frame_for_any_codec() {
    // A VRR client shows a skipped frame as a held picture. AV1 has its own
    // property for it (AMF_VIDEO_ENCODER_AV1_RATE_CONTROL_SKIP_FRAME); it is
    // optional so a driver without it keeps its default instead of failing.
    for (codec, name) in [
        (0, "RateControlSkipFrameEnable"),
        (1, "HevcRateControlSkipFrameEnable"),
        (2, "Av1RateControlSkipFrameEnable"),
    ] {
        for text in [
            "",
            "amd_rc=cbr\n",
            "amd_rc=vbr_peak\namd_usage=lowlatency\n",
        ] {
            let stream = Negotiated {
                codec,
                ..Default::default()
            };
            let skip: Vec<_> = amf(&Config::parse(text).unwrap(), &stream)
                .unwrap()
                .into_iter()
                .filter(|p| p.name.contains("RateControlSkipFrame"))
                .map(|p| (p.name, p.value, p.required))
                .collect();
            assert_eq!(
                skip,
                [(name.to_owned(), Value::Boolean(false), false)],
                "codec {codec}, config {text:?}"
            );
        }
    }
}
