//! The shapes the native decoders exchange: codec parameters derived from SPS/PPS, per-picture
//! slice and reference-marking info for hardware session parameters (Vulkan Video `Std*` video
//! structs, DXVA pic params, VA-API picture params), and the parse error type. Pure data, no
//! GPU or FFI types: Phase 2 maps these onto each API's structs.

use std::fmt;
use std::ops::Range;

use smallvec::SmallVec;

/// The coded picture's codec. Mirrors `mp4::Codec` (the bench-clip reader) without depending
/// on it: this layer consumes whatever access units the pipeline hands it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Codec {
    /// H.264/AVC (nal_unit types per `framing::h264_nal_type`).
    H264,
    /// HEVC/H.265 (`framing::hevc_nal_type`); parsed by `hevc::HevcParser` into
    /// `HevcPictureInfo` (the H.264-shaped `PictureInfo` stays H.264-only).
    Hevc,
    /// AV1 (OBU stream); parsed by `av1::Av1Parser` into `Av1PictureInfo` (the H.264-shaped
    /// `PictureInfo` stays H.264-only, so the unified `Parser` still reports it
    /// `UnsupportedPhase1`).
    Av1,
}

/// Slice kind, normalised from whichever syntax the codec uses (H.264 slice_type 0..=4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SliceKind {
    /// Intra slice.
    I,
    /// Predictive slice.
    P,
    /// Bidirectional slice.
    B,
    /// Switching predictive slice.
    Sp,
    /// Switching intra slice.
    Si,
}

/// Shared snapshot of one active parameter set. Pictures and the hardware
/// session usually refer to the same snapshot. A redefined SPS/PPS creates
/// a new snapshot even when its id did not change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Params<T>(std::sync::Arc<T>);

impl<T> Params<T> {
    pub fn new(value: T) -> Self {
        Self(std::sync::Arc::new(value))
    }
}

impl<T> std::ops::Deref for Params<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: Clone> std::ops::DerefMut for Params<T> {
    fn deref_mut(&mut self) -> &mut T {
        std::sync::Arc::make_mut(&mut self.0)
    }
}

/// The active H.264 sequence and picture parameters.
pub type CodecParams = Params<CodecParamSet>;

/// The active HEVC video, sequence and picture parameters.
pub type HevcParams = Params<HevcParamSet>;

/// Parameters a hardware decoder session is created from, derived from the active SPS/PPS.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodecParamSet {
    pub codec: Codec,
    /// `profile_idc` from the SPS.
    pub profile_idc: u32,
    /// `level_idc` from the SPS (e.g. 42 for level 4.2).
    pub level_idc: u32,
    /// `chroma_format_idc` from the SPS (1 is 4:2:0).
    pub chroma_format_idc: u8,
    /// Luma bit depth (8 + `bit_depth_luma_minus8`).
    pub bit_depth_luma: u8,
    /// Chroma bit depth (8 + `bit_depth_chroma_minus8`); equal to luma in the common case.
    pub bit_depth_chroma: u8,
    /// Coded size in samples, before SPS cropping.
    pub coded_width: u32,
    pub coded_height: u32,
    /// Display size in samples, after SPS cropping (what the presenter shows).
    pub display_width: u32,
    pub display_height: u32,
    /// `max_num_ref_frames` from the SPS: sizes the DPB as `dpb::Dpb::new` consumes it.
    pub max_num_ref_frames: u32,
    /// Codec-specific session detail (H.264 in Phase 1).
    pub h264: Option<H264Params>,
}

/// The H.264 SPS/PPS fields session parameters need beyond `CodecParams`: everything the
/// Vulkan Video session structs (`StdVideoH264SequenceParameterSet` /
/// `StdVideoH264PictureParameterSet` / `StdVideoH264ScalingLists` / VUI) mirror, scaling
/// lists included. The lists are the fully resolved ones: defaults and the spec's fallback
/// inference are already applied by the parser (its `scaling_lists_*` fields), so a hardware
/// session can be handed them verbatim when the corresponding present flag is set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct H264Params {
    pub sps_id: u8,
    pub pps_id: u8,
    pub constraint_set0_flag: bool,
    pub constraint_set1_flag: bool,
    pub constraint_set2_flag: bool,
    pub constraint_set3_flag: bool,
    pub constraint_set4_flag: bool,
    pub constraint_set5_flag: bool,
    pub separate_colour_plane_flag: bool,
    pub qpprime_y_zero_transform_bypass_flag: bool,
    /// `pic_width_in_mbs_minus1` from the SPS.
    pub pic_width_in_mbs_minus1: u32,
    /// `pic_height_in_map_units_minus1` from the SPS.
    pub pic_height_in_map_units_minus1: u32,
    pub frame_cropping_flag: bool,
    pub frame_crop_left_offset: u32,
    pub frame_crop_right_offset: u32,
    pub frame_crop_top_offset: u32,
    pub frame_crop_bottom_offset: u32,
    /// Whether the SPS carries scaling lists (`seq_scaling_matrix_present_flag`).
    pub seq_scaling_matrix_present_flag: bool,
    /// Resolved SPS 4x4 scaling lists, 6 entries of 16.
    pub scaling_lists_4x4: [[u8; 16]; 6],
    /// Resolved SPS 8x8 scaling lists, 6 entries of 64.
    pub scaling_lists_8x8: [[u8; 64]; 6],
    /// Whether the PPS carries scaling lists (`pic_scaling_matrix_present_flag`).
    pub pic_scaling_matrix_present_flag: bool,
    /// Resolved PPS 4x4 scaling lists (the SPS lists when the PPS flag is unset).
    pub pps_scaling_lists_4x4: [[u8; 16]; 6],
    /// Resolved PPS 8x8 scaling lists (the SPS lists when the PPS flag is unset).
    pub pps_scaling_lists_8x8: [[u8; 64]; 6],
    /// VUI parameters, when the SPS carries them. HRD parameter sets stay in the parser;
    /// their present flags are mirrored so a session builder can refuse rather than guess.
    pub vui: Option<H264VuiParams>,
    /// `log2_max_frame_num_minus4`; `MaxFrameNum = 2^(value + 4)`.
    pub log2_max_frame_num_minus4: u8,
    /// 0, 1 or 2 (H.264 §8.2.1).
    pub pic_order_cnt_type: u8,
    /// Type 0 only: `log2_max_pic_order_cnt_lsb_minus4`.
    pub log2_max_pic_order_cnt_lsb_minus4: u8,
    /// Type 0 only.
    pub delta_pic_order_always_zero_flag: bool,
    /// Type 0/1 only: POC step for non-reference pictures.
    pub offset_for_non_ref_pic: i32,
    /// Type 1 only.
    pub offset_for_top_to_bottom_field: i32,
    /// Type 1 only: length of the offset cycle (0 when the cycle is unused).
    pub num_ref_frames_in_pic_order_cnt_cycle: u8,
    /// Type 1 only: per-cycle POC offsets, `num_ref_frames_in_pic_order_cnt_cycle` entries.
    pub offset_for_ref_frame: Vec<i32>,
    /// Type 1 only: sum of one full cycle of `offset_for_ref_frame`.
    pub expected_delta_per_pic_order_cnt_cycle: i32,
    pub frame_mbs_only_flag: bool,
    pub mb_adaptive_frame_field_flag: bool,
    pub direct_8x8_inference_flag: bool,
    pub gaps_in_frame_num_value_allowed_flag: bool,
    /// PPS entropy coding mode (1 = CABAC).
    pub entropy_coding_mode_flag: bool,
    /// PPS `bottom_field_pic_order_in_frame_present_flag` (delta POC bottom present).
    pub bottom_field_pic_order_in_frame_present_flag: bool,
    pub weighted_pred_flag: bool,
    pub weighted_bipred_idc: u8,
    pub num_ref_idx_l0_default_active_minus1: u8,
    pub num_ref_idx_l1_default_active_minus1: u8,
    pub deblocking_filter_control_present_flag: bool,
    pub redundant_pic_cnt_present_flag: bool,
    pub constrained_intra_pred_flag: bool,
    pub transform_8x8_mode_flag: bool,
    pub pic_init_qp_minus26: i8,
    pub pic_init_qs_minus26: i8,
    pub chroma_qp_index_offset: i8,
    pub second_chroma_qp_index_offset: i8,
}

/// The SPS VUI scalar fields a hardware session mirrors (`StdVideoH264SequenceParameterSetVui`):
/// the parser's VUI without its HRD parameter sets (the present flags below say whether the
/// masked-out HRD data existed, so a builder that needs it fails visibly instead of guessing).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct H264VuiParams {
    pub aspect_ratio_info_present_flag: bool,
    pub aspect_ratio_idc: u8,
    pub sar_width: u16,
    pub sar_height: u16,
    pub overscan_info_present_flag: bool,
    pub overscan_appropriate_flag: bool,
    pub video_signal_type_present_flag: bool,
    pub video_format: u8,
    pub video_full_range_flag: bool,
    pub colour_description_present_flag: bool,
    pub colour_primaries: u8,
    pub transfer_characteristics: u8,
    pub matrix_coefficients: u8,
    pub chroma_loc_info_present_flag: bool,
    pub chroma_sample_loc_type_top_field: u8,
    pub chroma_sample_loc_type_bottom_field: u8,
    pub timing_info_present_flag: bool,
    pub num_units_in_tick: u32,
    pub time_scale: u32,
    pub fixed_frame_rate_flag: bool,
    pub nal_hrd_parameters_present_flag: bool,
    pub vcl_hrd_parameters_present_flag: bool,
    pub low_delay_hrd_flag: bool,
    pub pic_struct_present_flag: bool,
    pub bitstream_restriction_flag: bool,
    pub motion_vectors_over_pic_boundaries_flag: bool,
    pub max_bytes_per_pic_denom: u32,
    pub max_bits_per_mb_denom: u32,
    pub log2_max_mv_length_horizontal: u32,
    pub log2_max_mv_length_vertical: u32,
    pub max_num_reorder_frames: u32,
    pub max_dec_frame_buffering: u32,
}

/// The HEVC `profile_tier_level( )` fields a hardware session mirrors
/// (`StdVideoH265ProfileTierLevel`): every field cros-codecs exposes, sub-layer
/// arrays included (levels widened from the parser's `Level` enum to the raw idc).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HevcProfileTierLevel {
    pub general_profile_space: u8,
    pub general_tier_flag: bool,
    pub general_profile_idc: u8,
    pub general_profile_compatibility_flag: [bool; 32],
    pub general_progressive_source_flag: bool,
    pub general_interlaced_source_flag: bool,
    pub general_non_packed_constraint_flag: bool,
    pub general_frame_only_constraint_flag: bool,
    pub general_max_12bit_constraint_flag: bool,
    pub general_max_10bit_constraint_flag: bool,
    pub general_max_8bit_constraint_flag: bool,
    pub general_max_422chroma_constraint_flag: bool,
    pub general_max_420chroma_constraint_flag: bool,
    pub general_max_monochrome_constraint_flag: bool,
    pub general_intra_constraint_flag: bool,
    pub general_lower_bit_rate_constraint_flag: bool,
    pub general_max_14bit_constraint_flag: bool,
    pub general_one_picture_only_constraint_flag: bool,
    pub general_inbld_flag: bool,
    /// `general_level_idc` (e.g. 120 for level 4).
    pub general_level_idc: u32,
    pub sub_layer_profile_present_flag: [bool; 6],
    pub sub_layer_level_present_flag: [bool; 6],
    pub sub_layer_profile_space: [u8; 6],
    pub sub_layer_tier_flag: [bool; 6],
    pub sub_layer_profile_idc: [u8; 6],
    pub sub_layer_profile_compatibility_flag: [[bool; 32]; 6],
    pub sub_layer_progressive_source_flag: [bool; 6],
    pub sub_layer_interlaced_source_flag: [bool; 6],
    pub sub_layer_non_packed_constraint_flag: [bool; 6],
    pub sub_layer_frame_only_constraint_flag: [bool; 6],
    pub sub_layer_max_12bit_constraint_flag: [bool; 6],
    pub sub_layer_max_10bit_constraint_flag: [bool; 6],
    pub sub_layer_max_8bit_constraint_flag: [bool; 6],
    pub sub_layer_max_422chroma_constraint_flag: [bool; 6],
    pub sub_layer_max_420chroma_constraint_flag: [bool; 6],
    pub sub_layer_max_monochrome_constraint_flag: [bool; 6],
    pub sub_layer_intra_constraint_flag: [bool; 6],
    pub sub_layer_one_picture_only_constraint_flag: [bool; 6],
    pub sub_layer_lower_bit_rate_constraint_flag: [bool; 6],
    pub sub_layer_max_14bit_constraint_flag: [bool; 6],
    pub sub_layer_inbld_flag: [bool; 6],
    pub sub_layer_level_idc: [u32; 6],
}

/// HEVC scaling lists (`StdVideoH265ScalingLists`), as resolved by the parser:
/// when the corresponding data-present flag is unset the lists are the parser's
/// defaults and a session builder must not signal them as present.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HevcScalingLists {
    pub scaling_list_dc_coef_minus8_16x16: [i16; 6],
    pub scaling_list_dc_coef_minus8_32x32: [i16; 6],
    pub scaling_list_4x4: [[u8; 16]; 6],
    pub scaling_list_8x8: [[u8; 64]; 6],
    pub scaling_list_16x16: [[u8; 64]; 6],
    pub scaling_list_32x32: [[u8; 64]; 6],
}

impl Default for HevcScalingLists {
    fn default() -> Self {
        Self {
            scaling_list_dc_coef_minus8_16x16: [0; 6],
            scaling_list_dc_coef_minus8_32x32: [0; 6],
            scaling_list_4x4: [[0; 16]; 6],
            scaling_list_8x8: [[0; 64]; 6],
            scaling_list_16x16: [[0; 64]; 6],
            scaling_list_32x32: [[0; 64]; 6],
        }
    }
}

/// One `st_ref_pic_set( )` (HEVC §7.3.7), resolved by the parser (inter-set
/// prediction already applied). The per-entry vectors are trimmed to
/// `num_negative_pics` / `num_positive_pics`: `delta_poc_s0[k]` is a negative
/// POC delta, `delta_poc_s1[k]` a positive one, both relative to the current
/// picture, in the parser's signalled order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HevcShortTermRefPicSet {
    pub inter_ref_pic_set_prediction_flag: bool,
    pub delta_idx_minus1: u8,
    pub delta_rps_sign: bool,
    pub abs_delta_rps_minus1: u16,
    pub num_negative_pics: u8,
    pub num_positive_pics: u8,
    pub used_by_curr_pic_s0: Vec<bool>,
    pub used_by_curr_pic_s1: Vec<bool>,
    pub delta_poc_s0: Vec<i32>,
    pub delta_poc_s1: Vec<i32>,
    pub num_delta_pocs: u32,
    /// `used_by_curr_pic_flag[j]` / `use_delta_flag[j]` over the referenced
    /// set's positions (HEVC §7.4.8 inter-predicted derivation): `j` runs over
    /// the referenced set's negative entries, then its positive entries, then
    /// the `deltaRps` entry itself last — length `NumDeltaPocs[ref] + 1` for an
    /// inter-predicted set, empty otherwise. cros-codecs discards the
    /// signalled bits, so `hevc.rs` reconstructs them from the resolved
    /// deltas against the referenced set; a referenced entry shifted to POC
    /// delta 0 is dropped by the derivation either way and reconstructs as
    /// unused/unused-by-current, which derives identically.
    pub used_by_curr_pic_flag: Vec<bool>,
    pub use_delta_flag: Vec<bool>,
}

/// The HEVC SPS VUI scalar fields a hardware session mirrors
/// (`StdVideoH265SeqParameterSetVui`): the parser's VUI without its HRD
/// parameter sets (the present flag below says whether HRD data existed).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HevcVuiParams {
    pub aspect_ratio_info_present_flag: bool,
    pub aspect_ratio_idc: u32,
    pub sar_width: u32,
    pub sar_height: u32,
    pub overscan_info_present_flag: bool,
    pub overscan_appropriate_flag: bool,
    pub video_signal_type_present_flag: bool,
    pub video_format: u8,
    pub video_full_range_flag: bool,
    pub colour_description_present_flag: bool,
    pub colour_primaries: u32,
    pub transfer_characteristics: u32,
    pub matrix_coeffs: u32,
    pub chroma_loc_info_present_flag: bool,
    pub chroma_sample_loc_type_top_field: u32,
    pub chroma_sample_loc_type_bottom_field: u32,
    pub neutral_chroma_indication_flag: bool,
    pub field_seq_flag: bool,
    pub frame_field_info_present_flag: bool,
    pub default_display_window_flag: bool,
    pub def_disp_win_left_offset: u32,
    pub def_disp_win_right_offset: u32,
    pub def_disp_win_top_offset: u32,
    pub def_disp_win_bottom_offset: u32,
    pub timing_info_present_flag: bool,
    pub num_units_in_tick: u32,
    pub time_scale: u32,
    pub poc_proportional_to_timing_flag: bool,
    pub num_ticks_poc_diff_one_minus1: u32,
    pub hrd_parameters_present_flag: bool,
    pub bitstream_restriction_flag: bool,
    pub tiles_fixed_structure_flag: bool,
    pub motion_vectors_over_pic_boundaries_flag: bool,
    pub restricted_ref_pic_lists_flag: bool,
    pub min_spatial_segmentation_idc: u32,
    pub max_bytes_per_pic_denom: u32,
    pub max_bits_per_min_cu_denom: u32,
    pub log2_max_mv_length_horizontal: u32,
    pub log2_max_mv_length_vertical: u32,
}

/// The VPS fields session/DPB sizing mirrors, plus the VPS's own
/// profile-tier-level (cros exposes and parses it; a hardware session hands
/// it over independently of the SPS PTL). Layer-set and HRD data the parser
/// holds are not mirrored (see `hevc.rs` header).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HevcVpsParams {
    pub video_parameter_set_id: u8,
    pub max_layers_minus1: u8,
    pub max_sub_layers_minus1: u8,
    pub temporal_id_nesting_flag: bool,
    pub profile_tier_level: HevcProfileTierLevel,
    pub sub_layer_ordering_info_present_flag: bool,
    pub max_dec_pic_buffering_minus1: [u32; 7],
    pub max_num_reorder_pics: [u32; 7],
    pub max_latency_increase_plus1: [u32; 7],
    pub max_layer_id: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HevcSpsRangeExtension {
    pub transform_skip_rotation_enabled_flag: bool,
    pub transform_skip_context_enabled_flag: bool,
    pub implicit_rdpcm_enabled_flag: bool,
    pub explicit_rdpcm_enabled_flag: bool,
    pub extended_precision_processing_flag: bool,
    pub intra_smoothing_disabled_flag: bool,
    pub high_precision_offsets_enabled_flag: bool,
    pub persistent_rice_adaptation_enabled_flag: bool,
    pub cabac_bypass_alignment_enabled_flag: bool,
}

/// SPS SCC extension scalars, including the palette predictor initializer
/// entries cros-codecs exposes (`[[u32; 128]; 3]`, one array per component).
/// The first `num_palette_predictor_initializer_minus1 + 1` entries per
/// component are meaningful when
/// `palette_predictor_initializers_present_flag` is set; the rest are the
/// parser's zero defaults.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HevcSpsSccExtension {
    pub curr_pic_ref_enabled_flag: bool,
    pub palette_mode_enabled_flag: bool,
    pub palette_max_size: u8,
    pub delta_palette_max_predictor_size: u8,
    pub palette_predictor_initializers_present_flag: bool,
    pub num_palette_predictor_initializer_minus1: u8,
    pub palette_predictor_initializer: [[u32; 128]; 3],
    pub motion_vector_resolution_control_idc: u8,
    pub intra_boundary_filtering_disabled_flag: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HevcPpsRangeExtension {
    pub log2_max_transform_skip_block_size_minus2: u32,
    pub cross_component_prediction_enabled_flag: bool,
    pub chroma_qp_offset_list_enabled_flag: bool,
    pub diff_cu_chroma_qp_offset_depth: u32,
    pub chroma_qp_offset_list_len_minus1: u32,
    pub cb_qp_offset_list: [i32; 6],
    pub cr_qp_offset_list: [i32; 6],
    pub log2_sao_offset_scale_luma: u32,
    pub log2_sao_offset_scale_chroma: u32,
}

/// PPS SCC extension scalars, including the palette predictor initializer
/// entries cros-codecs exposes. cros stores them as `u8` (an entry whose
/// value exceeds `u8` fails its parse with an error, never a truncation);
/// the first `num_palette_predictor_initializers` entries per component are
/// meaningful when `palette_predictor_initializers_present_flag` is set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HevcPpsSccExtension {
    pub curr_pic_ref_enabled_flag: bool,
    pub residual_adaptive_colour_transform_enabled_flag: bool,
    pub slice_act_qp_offsets_present_flag: bool,
    pub act_y_qp_offset_plus5: i8,
    pub act_cb_qp_offset_plus5: i8,
    pub act_cr_qp_offset_plus3: i8,
    pub palette_predictor_initializers_present_flag: bool,
    pub num_palette_predictor_initializers: u8,
    pub monochrome_palette_flag: bool,
    pub luma_bit_depth_entry_minus8: u8,
    pub chroma_bit_depth_entry_minus8: u8,
    pub palette_predictor_initializer: [[u8; 128]; 3],
}

/// The HEVC SPS/PPS fields a hardware session is created from
/// (`StdVideoH265SeqParameterSet` / `StdVideoH265PictureParameterSet` mirrors),
/// resolved from the active parameter sets exactly as the parser stored them
/// (sub-layer ordering arrays keep the parser's slots: when
/// `sub_layer_ordering_info_present_flag` is unset only the highest slot was
/// signalled, and the picture info resolves the current sub-layer for you).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HevcParamSet {
    /// The VPS the SPS referenced, when it was parsed before the SPS.
    pub vps: Option<HevcVpsParams>,
    pub video_parameter_set_id: u8,
    pub sps_id: u8,
    pub pps_id: u8,
    pub max_sub_layers_minus1: u8,
    pub temporal_id_nesting_flag: bool,
    pub profile_tier_level: HevcProfileTierLevel,
    pub chroma_format_idc: u8,
    /// `ChromaArrayType` (0 when separate colour planes are coded).
    pub chroma_array_type: u8,
    pub separate_colour_plane_flag: bool,
    /// Coded size in luma samples, before conformance cropping.
    pub coded_width: u32,
    pub coded_height: u32,
    /// Display size after conformance cropping.
    pub display_width: u32,
    pub display_height: u32,
    pub conformance_window_flag: bool,
    pub conf_win_left_offset: u32,
    pub conf_win_right_offset: u32,
    pub conf_win_top_offset: u32,
    pub conf_win_bottom_offset: u32,
    /// Raw `bit_depth_luma_minus8` (add 8 for the bit depth).
    pub bit_depth_luma_minus8: u8,
    /// Raw `bit_depth_chroma_minus8`.
    pub bit_depth_chroma_minus8: u8,
    /// `log2_max_pic_order_cnt_lsb_minus4`; `MaxPicOrderCntLsb = 2^(value + 4)`.
    pub log2_max_pic_order_cnt_lsb_minus4: u8,
    pub sub_layer_ordering_info_present_flag: bool,
    pub max_dec_pic_buffering_minus1: [u8; 7],
    pub max_num_reorder_pics: [u8; 7],
    pub max_latency_increase_plus1: [u8; 7],
    pub log2_min_luma_coding_block_size_minus3: u8,
    pub log2_diff_max_min_luma_coding_block_size: u8,
    pub log2_min_luma_transform_block_size_minus2: u8,
    pub log2_diff_max_min_luma_transform_block_size: u8,
    pub max_transform_hierarchy_depth_inter: u8,
    pub max_transform_hierarchy_depth_intra: u8,
    pub scaling_list_enabled_flag: bool,
    pub scaling_list_data_present_flag: bool,
    pub scaling_lists: HevcScalingLists,
    pub amp_enabled_flag: bool,
    pub sample_adaptive_offset_enabled_flag: bool,
    pub pcm_enabled_flag: bool,
    pub pcm_sample_bit_depth_luma_minus1: u8,
    pub pcm_sample_bit_depth_chroma_minus1: u8,
    pub log2_min_pcm_luma_coding_block_size_minus3: u8,
    pub log2_diff_max_min_pcm_luma_coding_block_size: u8,
    pub pcm_loop_filter_disabled_flag: bool,
    pub num_short_term_ref_pic_sets: u8,
    /// SPS short-term reference picture sets, resolved, in signalled order.
    pub short_term_ref_pic_sets: Vec<HevcShortTermRefPicSet>,
    pub long_term_ref_pics_present_flag: bool,
    pub num_long_term_ref_pics_sps: u8,
    /// First `num_long_term_ref_pics_sps` entries of the SPS long-term arrays.
    pub lt_ref_pic_poc_lsb_sps: Vec<u32>,
    pub used_by_curr_pic_lt_sps_flag: Vec<bool>,
    pub temporal_mvp_enabled_flag: bool,
    pub strong_intra_smoothing_enabled_flag: bool,
    /// VUI parameters, when the SPS carries them (HRD sets stay in the parser).
    pub vui: Option<HevcVuiParams>,
    pub extension_present_flag: bool,
    /// SPS range extension, when `sps_range_extension_flag` was set.
    pub range_extension: Option<HevcSpsRangeExtension>,
    pub scc_extension_flag: bool,
    /// SPS SCC extension scalars, when `sps_scc_extension_flag` was set.
    pub scc_extension: Option<HevcSpsSccExtension>,
    // PPS below.
    pub dependent_slice_segments_enabled_flag: bool,
    pub output_flag_present_flag: bool,
    pub num_extra_slice_header_bits: u8,
    pub sign_data_hiding_enabled_flag: bool,
    pub cabac_init_present_flag: bool,
    pub num_ref_idx_l0_default_active_minus1: u8,
    pub num_ref_idx_l1_default_active_minus1: u8,
    pub init_qp_minus26: i8,
    pub constrained_intra_pred_flag: bool,
    pub transform_skip_enabled_flag: bool,
    pub cu_qp_delta_enabled_flag: bool,
    pub diff_cu_qp_delta_depth: u8,
    pub cb_qp_offset: i8,
    pub cr_qp_offset: i8,
    pub slice_chroma_qp_offsets_present_flag: bool,
    pub weighted_pred_flag: bool,
    pub weighted_bipred_flag: bool,
    pub transquant_bypass_enabled_flag: bool,
    pub tiles_enabled_flag: bool,
    pub entropy_coding_sync_enabled_flag: bool,
    pub num_tile_columns_minus1: u8,
    pub num_tile_rows_minus1: u8,
    pub uniform_spacing_flag: bool,
    /// First `num_tile_columns_minus1` entries (meaningful when tiles are on).
    pub column_width_minus1: Vec<u32>,
    /// First `num_tile_rows_minus1` entries.
    pub row_height_minus1: Vec<u32>,
    pub loop_filter_across_tiles_enabled_flag: bool,
    pub loop_filter_across_slices_enabled_flag: bool,
    pub deblocking_filter_control_present_flag: bool,
    pub deblocking_filter_override_enabled_flag: bool,
    pub deblocking_filter_disabled_flag: bool,
    pub beta_offset_div2: i8,
    pub tc_offset_div2: i8,
    pub pps_scaling_list_data_present_flag: bool,
    pub pps_scaling_lists: HevcScalingLists,
    pub lists_modification_present_flag: bool,
    pub log2_parallel_merge_level_minus2: u8,
    pub slice_segment_header_extension_present_flag: bool,
    pub pps_extension_present_flag: bool,
    /// PPS range extension, when `pps_range_extension_flag` was set.
    pub pps_range_extension: Option<HevcPpsRangeExtension>,
    pub pps_scc_extension_flag: bool,
    /// PPS SCC extension scalars, when `pps_scc_extension_flag` was set.
    pub pps_scc_extension: Option<HevcPpsSccExtension>,
}

/// What an HEVC slice signals for its own blocks (§7.3.6.1). Slices of one picture may differ
/// in any of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HevcSliceHeader {
    pub slice_type: SliceKind,
    pub sao_luma_flag: bool,
    pub sao_chroma_flag: bool,
    /// Resolved (override or PPS default) active-minus-one counts.
    pub num_ref_idx_l0_active_minus1: u8,
    pub num_ref_idx_l1_active_minus1: u8,
    pub ref_pic_list_modification: HevcRefPicListModification,
    pub mvd_l1_zero_flag: bool,
    pub cabac_init_flag: bool,
    pub collocated_from_l0_flag: bool,
    pub collocated_ref_idx: u8,
    /// Present only when weighted prediction applies to this slice type.
    pub pred_weight_table: Option<HevcPredWeightTable>,
    pub five_minus_max_num_merge_cand: u8,
    /// `slice_qp_delta` syntax value.
    pub slice_qp_delta: i8,
    pub slice_cb_qp_offset: i8,
    pub slice_cr_qp_offset: i8,
    pub deblocking_filter_disabled_flag: bool,
    pub beta_offset_div2: i8,
    pub tc_offset_div2: i8,
    pub loop_filter_across_slices_enabled_flag: bool,
}

/// One HEVC slice segment's location and header extent inside its access unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HevcSliceInfo {
    /// A dependent segment has the header of the slice it continues.
    pub header: std::sync::Arc<HevcSliceHeader>,
    /// The slice NAL payload range (2-byte NAL header included) in the AU.
    pub nal_range: Range<usize>,
    /// `slice_segment_address` (first CTB of the segment, raster scan).
    pub segment_address: u32,
    pub first_slice_segment_in_pic_flag: bool,
    pub dependent_slice_segment_flag: bool,
    /// Slice header size in RBSP bits, behind the NAL header (cros accounting,
    /// as in `SliceInfo`).
    pub header_bit_size: usize,
    /// Emulation-prevention bytes inside the slice header, as counted by the parser.
    pub header_emulation_prevention_bytes: usize,
    /// The segment's signalled `entry_point_offset_minus1[i]` values, verbatim
    /// from cros-codecs (trimmed to its `num_entry_point_offsets`): per the HEVC
    /// spec each value plus 1 is the size in bytes of subset `i` of the slice
    /// segment data (the subsets are tile columns or WPP rows within this
    /// segment), *not* a cumulative position. Empty when tiles and WPP sync are
    /// both off, and for dependent segments (whose headers signal no entry
    /// points). This is the form the VA-API subsets buffer carries.
    pub entry_point_offset_minus1: Vec<u32>,
    /// Cumulative entry-point positions derived from
    /// `entry_point_offset_minus1`: `entry_point_offsets[i]` is the byte offset
    /// of subset `i + 1`'s first byte relative to the first byte of this
    /// segment's slice data (the byte after the slice segment header), i.e. the
    /// prefix sum of the first `i + 1` subset sizes (`minus1 + 1` each). Same
    /// length as `entry_point_offset_minus1`, strictly increasing wherever the
    /// derivation did not saturate at `u32::MAX` on a crafted maximal value.
    pub entry_point_offsets: Vec<u32>,
}

/// HEVC `ref_pic_list_modification( )` (HEVC §7.3.8): explicit list entries,
/// carried through for Phase 2 list construction.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HevcRefPicListModification {
    pub ref_pic_list_modification_flag_l0: bool,
    pub list_entry_l0: Vec<u32>,
    pub ref_pic_list_modification_flag_l1: bool,
    pub list_entry_l1: Vec<u32>,
}

/// HEVC `pred_weight_table( )` (§7.3.8.3), mirrored verbatim (15 entries).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HevcPredWeightTable {
    pub luma_log2_weight_denom: u8,
    pub delta_chroma_log2_weight_denom: i8,
    pub chroma_log2_weight_denom: u8,
    pub luma_weight_l0_flag: [bool; 15],
    pub chroma_weight_l0_flag: [bool; 15],
    pub delta_luma_weight_l0: [i8; 15],
    pub luma_offset_l0: [i8; 15],
    pub delta_chroma_weight_l0: [[i8; 2]; 15],
    pub delta_chroma_offset_l0: [[i16; 2]; 15],
    pub luma_weight_l1_flag: [bool; 15],
    pub chroma_weight_l1_flag: [bool; 15],
    pub delta_luma_weight_l1: [i8; 15],
    pub luma_offset_l1: [i8; 15],
    pub delta_chroma_weight_l1: [[i8; 2]; 15],
    pub delta_chroma_offset_l1: [[i16; 2]; 15],
}

/// Everything parsed from one HEVC coded picture: the session parameters in
/// force, the picture's identity for the DPB (`poc`, NAL type, temporal id),
/// slice layout, the resolved short-term RPS and the header fields every slice of
/// a picture shares.
#[derive(Clone, Debug, PartialEq)]
pub struct HevcPictureInfo {
    pub codec: Codec,
    /// Active SPS/PPS parameters (cloned from the parser's cache).
    pub params: HevcParams,
    /// Full picture order count from `poc::HevcPocState` (IDR: 0).
    pub poc: i32,
    /// `slice_pic_order_cnt_lsb` as signalled (HEVC §7.4.7.1); 0 for IDR, where
    /// the syntax element is absent (`poc_lsb_present` false).
    pub pic_order_cnt_lsb: u32,
    pub poc_lsb_present: bool,
    /// Raw `nal_unit_type` of the picture's slices (HEVC table 7-1).
    pub nal_unit_type: u8,
    pub nuh_layer_id: u8,
    pub temporal_id_plus1: u8,
    /// IDR_W_RADL (19) or IDR_N_LP (20).
    pub is_idr: bool,
    /// Any IRAP picture (BLA*, IDR*, CRA, reserved IRAP 22/23).
    pub is_irap: bool,
    /// Whether pictures of the same sub-layer may refer to this one: every NAL type
    /// except the sub-layer non-reference ones (TRAIL_N, TSA_N, STSA_N, RADL_N, RASL_N,
    /// RSV_VCL_N10/N12/N14).
    pub is_reference: bool,
    pub first_slice_segment_in_pic_flag: bool,
    pub dependent_slice_segment_flag: bool,
    pub no_output_of_prior_pics_flag: bool,
    pub pic_output_flag: bool,
    pub colour_plane_id: u8,
    pub short_term_ref_pic_set_sps_flag: bool,
    pub short_term_ref_pic_set_idx: u8,
    /// `CurrRpsIdx` as stored by the parser.
    pub curr_rps_idx: u8,
    /// RBSP bit length of the slice-signalled `st_ref_pic_set( )` syntax
    /// (cros-codecs `SliceHeader::st_rps_bits`: the bits the RPS consumed
    /// minus emulation-prevention bytes), i.e. DXVA
    /// `wNumBitsForShortTermRPSInSlice`. `Some` only for a non-IDR picture
    /// whose slice header signals its own RPS
    /// (`short_term_ref_pic_set_sps_flag == false`); `None` for SPS sets
    /// and IDR pictures, which signal no RPS bits in the slice header.
    pub slice_rps_bit_length: Option<u32>,
    /// `NumDeltaPocs[RefRpsIdx]`, i.e. DXVA `ucNumDeltaPocsOfRefRpsIdx`:
    /// for a slice-signalled inter-predicted RPS, the referenced SPS set's
    /// `num_delta_pocs` (`curr_rps_idx - (delta_idx_minus1 + 1)`);
    /// `Some(0)` for a slice-signalled explicit RPS (FFmpeg's
    /// `rps_idx_num_delta_pocs` is assigned only in the predicted branch —
    /// the driver needs no referenced count when the counts are signalled
    /// in the slice bits themselves). `None` for SPS sets and IDR
    /// pictures, and for an inter-predicted slice RPS whose referenced
    /// set could not be derived (a builder must refuse that case rather
    /// than submit 0).
    pub slice_rps_ref_delta_count: Option<u32>,
    /// The picture's resolved short-term RPS: the SPS set at
    /// `short_term_ref_pic_set_idx` when the SPS flag is set, else the set
    /// signalled directly in the slice header.
    pub short_term_ref_pic_set: HevcShortTermRefPicSet,
    /// Resolved POC deltas of that set, negatives then positives
    /// (`delta_poc_s0` followed by `delta_poc_s1`).
    pub short_term_ref_poc_deltas: Vec<i32>,
    /// Entries of the set used by the current picture, per list side.
    pub rps_num_used_by_curr_pic_s0: u32,
    pub rps_num_used_by_curr_pic_s1: u32,
    /// `NumPicTotalCurr` from the slice header (short- + long-term used).
    pub num_pic_total_curr: u32,
    pub num_long_term_sps: u8,
    pub num_long_term_pics: u8,
    /// First `num_long_term_sps + num_long_term_pics` entries of each array
    /// (the parser's slice arrays hold 16; see `hevc.rs` header).
    pub lt_idx_sps: Vec<u8>,
    pub poc_lsb_lt: Vec<u32>,
    pub used_by_curr_pic_lt: Vec<bool>,
    pub delta_poc_msb_present_flag: Vec<bool>,
    pub delta_poc_msb_cycle_lt: Vec<u32>,
    /// `slice_temporal_mvp_enabled_flag`, the same in every slice.
    pub temporal_mvp_enabled_flag: bool,
    /// Sub-layer ordering resolved for this picture's temporal id: the values
    /// at index = temporal id when the SPS signals per-sub-layer values, else
    /// at `sps_max_sub_layers_minus1` (which then applies to all sub-layers).
    pub max_dec_pic_buffering_minus1: u32,
    pub max_num_reorder_pics: u32,
    pub max_latency_increase_plus1: u32,
    /// Every slice segment of the picture, in decoding order.
    pub slices: Vec<HevcSliceInfo>,
    /// Dynamic HDR metadata found in this access unit's SEI/RPU payloads.
    pub sei: crate::native_decode::SeiMetadata,
}

#[cfg(test)]
impl HevcPictureInfo {
    /// Changes the header of the first slice.
    pub(crate) fn edit_slice(&mut self, edit: impl FnOnce(&mut HevcSliceHeader)) {
        edit(std::sync::Arc::make_mut(&mut self.slices[0].header));
    }

    /// Makes the first slice predict from every picture its reference set offers.
    pub(crate) fn read_every_reference(&mut self) {
        self.edit_slice(|header| {
            header.slice_type = SliceKind::P;
            header.num_ref_idx_l0_active_minus1 = 14;
            header.ref_pic_list_modification = Default::default();
        });
    }
}

/// AV1 `frame_type` (AV1 §6.8.11), raw discriminants as signalled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Av1FrameType {
    #[default]
    KeyFrame = 0,
    InterFrame = 1,
    IntraOnlyFrame = 2,
    SwitchFrame = 3,
}

/// One AV1 operating point (`StdVideoDecodeAV1SequenceHeader` operating-point
/// entry), as exposed by the parser for every signalled operating point.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Av1OperatingPoint {
    pub seq_level_idx: u8,
    pub seq_tier: u8,
    /// `operating_point_idc` for this operating point.
    pub idc: u16,
    pub decoder_model_present_for_this_op: bool,
    pub decoder_buffer_delay: u32,
    pub encoder_buffer_delay: u32,
    pub low_delay_mode_flag: bool,
    pub initial_display_delay_present_for_this_op: bool,
    pub initial_display_delay_minus_1: u32,
}

/// AV1 `timing_info( )`, when the sequence header signals it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Av1TimingInfo {
    pub num_units_in_display_tick: u32,
    pub time_scale: u32,
    pub equal_picture_interval: bool,
    pub num_ticks_per_picture_minus_1: u32,
}

/// AV1 `decoder_model_info( )`, when the sequence header signals it. Sequences
/// that signal it are rejected by `av1::Av1Parser`'s panic guard (see `av1.rs`);
/// the shape is kept so a builder sees the flag rather than guessing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Av1DecoderModelInfo {
    pub buffer_delay_length_minus_1: u8,
    pub num_units_in_decoding_tick: u32,
    pub buffer_removal_time_length_minus_1: u8,
    pub frame_presentation_time_length_minus_1: u32,
}

/// The AV1 sequence-header fields a hardware session is created from
/// (`StdVideoDecodeAV1SequenceHeader` mirror): profile/still-picture flags,
/// operating points, timing/decoder-model info, frame-size bit widths,
/// order-hint and screen-content/integer-MV forcing, tool enables, and the
/// colour description (raw H.273 code points; `chroma_sample_position` is the
/// raw 2-bit value).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Av1SeqParams {
    pub seq_profile: u8,
    pub still_picture: bool,
    pub reduced_still_picture_header: bool,
    pub frame_width_bits_minus_1: u8,
    pub frame_height_bits_minus_1: u8,
    /// `max_frame_width_minus_1` + 1, in luma samples.
    pub max_frame_width: u32,
    /// `max_frame_height_minus_1` + 1, in luma samples.
    pub max_frame_height: u32,
    pub frame_id_numbers_present_flag: bool,
    pub delta_frame_id_length_minus_2: u32,
    pub additional_frame_id_length_minus_1: u32,
    pub use_128x128_superblock: bool,
    pub enable_filter_intra: bool,
    pub enable_intra_edge_filter: bool,
    pub enable_interintra_compound: bool,
    pub enable_masked_compound: bool,
    pub enable_warped_motion: bool,
    pub enable_order_hint: bool,
    pub enable_dual_filter: bool,
    pub enable_jnt_comp: bool,
    pub enable_ref_frame_mvs: bool,
    pub seq_choose_screen_content_tools: bool,
    /// SELECT (2) means the frame header signals it per frame.
    pub seq_force_screen_content_tools: u32,
    pub seq_choose_integer_mv: bool,
    /// SELECT (2) means the frame header signals it per frame.
    pub seq_force_integer_mv: u32,
    pub order_hint_bits_minus_1: i32,
    pub order_hint_bits: i32,
    pub enable_superres: bool,
    pub enable_cdef: bool,
    pub enable_restoration: bool,
    /// Sequence-level `film_grain_params_present`.
    pub film_grain_params_present: bool,
    pub operating_points_cnt_minus_1: u32,
    /// The `operating_points_cnt_minus_1 + 1` signalled operating points.
    pub operating_points: std::sync::Arc<[Av1OperatingPoint]>,
    pub timing_info_present_flag: bool,
    pub timing_info: Option<Av1TimingInfo>,
    pub decoder_model_info_present_flag: bool,
    pub decoder_model_info: Option<Av1DecoderModelInfo>,
    pub initial_display_delay_present_flag: bool,
    pub color_description_present_flag: bool,
    pub color_primaries: u8,
    pub transfer_characteristics: u8,
    pub matrix_coefficients: u8,
    pub color_range: bool,
    pub mono_chrome: bool,
    pub chroma_subsampling_x: bool,
    pub chroma_subsampling_y: bool,
    /// Raw `chroma_sample_position` (0 unknown, 1 vertical, 2 colocated).
    pub chroma_sample_position: u8,
    pub separate_uv_delta_q: bool,
    pub high_bitdepth: bool,
    pub twelve_bit: bool,
    /// Luma bit depth (8, 10 or 12).
    pub bit_depth: u32,
}

/// AV1 `loop_filter( )` for one frame (`StdVideoAV1LoopFilter` mirror plus the
/// `delta_lf_*` picture flags/coded resolutions `StdVideoDecodeAV1PictureInfo`
/// carries beside it).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Av1LoopFilterInfo {
    pub loop_filter_level: [u8; 4],
    pub loop_filter_sharpness: u8,
    pub loop_filter_delta_enabled: bool,
    pub loop_filter_delta_update: bool,
    pub loop_filter_ref_deltas: [i8; 8],
    pub loop_filter_mode_deltas: [i8; 2],
    pub delta_lf_present: bool,
    pub delta_lf_res: u8,
    pub delta_lf_multi: bool,
}

/// AV1 `segmentation( )` for one frame (`StdVideoAV1Segmentation` mirror plus
/// the four picture flags). `seg_id_pre_skip`/`last_active_seg_id` stay in the
/// parser: the std struct has no field for them (the driver derives them from
/// the bitstream).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Av1SegmentationInfo {
    pub segmentation_enabled: bool,
    pub segmentation_update_map: bool,
    pub segmentation_temporal_update: bool,
    pub segmentation_update_data: bool,
    pub feature_enabled: [[bool; 8]; 8],
    pub feature_data: [[i16; 8]; 8],
}

/// AV1 `cdef( )` for one frame (`StdVideoAV1CDEF` mirror; `cdef_damping` keeps
/// the parser's already-offset value — the std struct carries it minus 3).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Av1CdefInfo {
    pub cdef_damping: u32,
    pub cdef_bits: u32,
    pub cdef_y_pri_strength: [u32; 8],
    pub cdef_y_sec_strength: [u32; 8],
    pub cdef_uv_pri_strength: [u32; 8],
    pub cdef_uv_sec_strength: [u32; 8],
}

/// AV1 `loop_restoration( )` for one frame (`StdVideoAV1LoopRestoration`
/// mirror plus the `UsesLr`/`usesChromaLr` picture flags; restoration types
/// are raw AV1 discriminants). The shift sizes stay in the parser (no std
/// fields).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Av1LoopRestorationInfo {
    pub frame_restoration_type: [u32; 3],
    pub loop_restoration_size: [u16; 3],
    pub uses_lr: bool,
    pub uses_chroma_lr: bool,
}

/// AV1 global motion for one frame (`StdVideoAV1GlobalMotion` mirror, indexed
/// by reference slot as the parser stores it; `is_global`/`warp_valid` and
/// friends stay in the parser — no std fields).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Av1GlobalMotionInfo {
    pub gm_type: [u32; 8],
    pub gm_params: [[i32; 6]; 8],
}

impl Av1GlobalMotionInfo {
    /// Whether the warp filter can follow `matrix`, the AV1 specification's `warpValid` (7.11.3.6):
    /// it warps in two shears, each too weak for a strong turn or stretch. The predictor falls back
    /// to plain motion for the others, and the driver has to be told which those are. Pure.
    pub fn warp_valid(matrix: &[i32; 6]) -> bool {
        const ONE: i128 = 1 << 16;
        fn round_signed(value: i128, bits: u32) -> i128 {
            let half = (1 << bits) >> 1;
            if value < 0 {
                -((half - value) >> bits)
            } else {
                (value + half) >> bits
            }
        }
        let reduce = |value: i128| round_signed(value.clamp(-32768, 32767), 6) << 6;
        let m = matrix.map(i128::from);
        if m[2] <= 0 {
            return false;
        }
        // The specification's `resolveDivisor`: 2^shift / divisor, by the top 8 bits after the first.
        let log2 = matrix[2].ilog2();
        let rest = m[2] - (1 << log2);
        let fraction = if log2 > 8 {
            round_signed(rest, log2 - 8)
        } else {
            rest << (8 - log2)
        };
        // `Div_Lut`: 2^14 * 256 / (256 + fraction), rounded.
        let factor = ((1 << 22) + (256 + fraction) / 2) / (256 + fraction);
        let shift = log2 + 14;
        let alpha = reduce(m[2] - ONE);
        let beta = reduce(m[3]);
        let gamma = reduce(round_signed(m[4] * ONE * factor, shift));
        let delta = reduce(m[5] - round_signed(m[3] * m[4] * factor, shift) - ONE);
        4 * alpha.abs() + 7 * beta.abs() < ONE && 4 * gamma.abs() + 4 * delta.abs() < ONE
    }
}

/// AV1 film grain for one frame (`StdVideoAV1FilmGrain` mirror; point/coeff
/// arrays keep the parser's widths — the builder copies the std widths and
/// refuses counts beyond them).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Av1FilmGrainInfo {
    pub apply_grain: bool,
    pub update_grain: bool,
    pub chroma_scaling_from_luma: bool,
    pub overlap_flag: bool,
    pub clip_to_restricted_range: bool,
    pub grain_scaling_minus_8: u8,
    pub ar_coeff_lag: u8,
    pub ar_coeff_shift_minus_6: u8,
    pub grain_scale_shift: u8,
    pub grain_seed: u16,
    pub film_grain_params_ref_idx: u8,
    pub num_y_points: u8,
    pub point_y_value: [u8; 16],
    pub point_y_scaling: [u8; 16],
    pub num_cb_points: u8,
    pub point_cb_value: [u8; 16],
    pub point_cb_scaling: [u8; 16],
    pub num_cr_points: u8,
    pub point_cr_value: [u8; 16],
    pub point_cr_scaling: [u8; 16],
    pub ar_coeffs_y_plus_128: [u8; 25],
    pub ar_coeffs_cb_plus_128: [u8; 25],
    pub ar_coeffs_cr_plus_128: [u8; 25],
    pub cb_mult: u8,
    pub cb_luma_mult: u8,
    pub cb_offset: u16,
    pub cr_mult: u8,
    pub cr_luma_mult: u8,
    pub cr_offset: u16,
}

/// AV1 `tile_info( )` for one frame (`StdVideoDecodeAV1TileInfo` mirror):
/// per-tile superblock extents and MI starts. Only the signalled grid is
/// active (`mi_*_starts` keep the parser's sentinel entry at index
/// `tile_cols`/`tile_rows`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Av1TileInfo {
    pub uniform_tile_spacing_flag: bool,
    pub tile_cols: u32,
    pub tile_rows: u32,
    pub tile_cols_log2: u32,
    pub tile_rows_log2: u32,
    pub tile_size_bytes: u32,
    pub context_update_tile_id: u32,
    pub width_in_sbs_minus_1: [u32; 64],
    pub height_in_sbs_minus_1: [u32; 64],
    pub mi_col_starts: [u32; 65],
    pub mi_row_starts: [u32; 65],
}

/// One AV1 tile's byte range and MI extent inside its access unit (the range
/// covers tile *data* only: tile-group header bits and per-tile size fields
/// sit before it, described by the owning `Av1TileGroupInfo`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Av1TileRange {
    /// Raster-scan tile index (`tg_start` plus position in the group).
    pub tile_index: u32,
    pub tile_row: u32,
    pub tile_col: u32,
    pub mi_row_start: u32,
    pub mi_row_end: u32,
    pub mi_col_start: u32,
    pub mi_col_end: u32,
    pub range: Range<usize>,
}

/// One tile-group OBU of a picture: where it sits in the access unit and the
/// tiles it carries. For a frame OBU the tile group is embedded, and
/// `obu_range` is the tile-data subrange of that OBU (from the end of the
/// frame header to the end of the OBU), not the whole OBU.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Av1TileGroupInfo {
    pub obu_range: Range<usize>,
    pub tile_start_and_end_present_flag: bool,
    pub tg_start: u32,
    pub tg_end: u32,
    pub tiles: SmallVec<[Av1TileRange; 1]>,
}

/// The per-picture AV1 frame-header fields a hardware session mirrors
/// (`StdVideoDecodeAV1PictureInfo` inputs): type, show/showable flags,
/// order hint and primary/reference slots, refresh flags, the signalled
/// `ref_order_hint` array, sizes, screen-content/external-MV tools and the
/// tile grid. Slot order hints are the parser's own refreshed-slot mirror
/// (see `av1.rs`): `slot_order_hints` snapshots the slots *before* this
/// frame's refresh update, and `primary_ref_order_hint` is the snapshot hint
/// of the primary reference's slot.
#[derive(Clone, Debug, PartialEq)]
pub struct Av1FrameInfo {
    pub frame_type: Av1FrameType,
    pub show_existing_frame: bool,
    /// `frame_to_show_map_idx` (the reference slot shown), meaningful only
    /// when `show_existing_frame` is set.
    pub frame_to_show_map_idx: u8,
    pub show_frame: bool,
    pub showable_frame: bool,
    /// `order_hint` as signalled; for `show_existing_frame` rows the slot hint
    /// of `frame_to_show_map_idx` (the syntax element is absent there).
    pub order_hint: u32,
    /// Raw `primary_ref_frame` (7 = `PRIMARY_REF_NONE`).
    pub primary_ref_frame: u32,
    /// The reference *slot* behind `primary_ref_frame`
    /// (`ref_frame_indices[primary_ref_frame]`), when one is selected.
    pub primary_ref_slot: Option<u8>,
    /// The tracked order hint of `primary_ref_slot`, when known.
    pub primary_ref_order_hint: Option<u32>,
    pub refresh_frame_flags: u32,
    /// `ref_frame_idx[0..7]` (LAST, LAST2, LAST3, GOLDEN, BWDREF, ALTREF2,
    /// ALTREF slots), resolved by the parser.
    pub ref_frame_indices: [u8; 7],
    /// The frame header's signalled `ref_order_hint[0..8]`, verbatim. Only
    /// meaningful when error-resilient order-hint signalling was present for
    /// this frame; zeros otherwise (the tracked values are in
    /// `slot_order_hints`).
    pub ref_order_hint: [u32; 8],
    /// Tracked order hint per reference slot (0..8) before this frame's
    /// refresh update; `None` for never-refreshed slots.
    pub slot_order_hints: [Option<u32>; 8],
    /// Resolved order hint per AV1 reference *name* (`INTRA_FRAME=0`,
    /// `LAST_FRAME=1`..`ALTREF_FRAME=7`), as computed by the parser from
    /// `ref_frame_idx` (`OrderHints[8]` in AV1 / Vulkan).
    pub order_hints: [u32; 8],
    /// `expectedFrameId[0..7]` for inter frames when `frame_id_numbers_present_flag`
    /// is set (`cros-codecs` validates each against its tracked `ref_frame_id` on
    /// `ref_frame_idx[i]`, so it matches the pre-refresh slot frame IDs). Zeros
    /// when frame IDs are absent or for intra/show-existing frames.
    pub expected_frame_id: [u32; 8],
    pub render_width: u32,
    pub render_height: u32,
    /// Coded size after superres downscaling (the parser's `frame_width`).
    pub frame_width: u32,
    pub frame_height: u32,
    /// Upscaled (pre-superres) width.
    pub upscaled_width: u32,
    pub tile_info: Av1TileInfo,
    pub error_resilient_mode: bool,
    /// 0 or 1 as resolved (seq-forced or signalled).
    pub allow_screen_content_tools: u32,
    pub force_integer_mv: u32,
    pub allow_intrabc: bool,
    pub frame_size_override_flag: bool,
    pub render_and_frame_size_different: bool,
    pub disable_cdf_update: bool,
    pub frame_refs_short_signaling: bool,
    pub last_frame_idx: u8,
    pub gold_frame_idx: u8,
    pub current_frame_id: u32,
    /// `quantization_params.base_q_idx` (the frame quantiser index).
    pub base_q_idx: u32,
    /// Header size in bytes inside the frame/frame-header OBU payload (where
    /// tile data starts, for a frame OBU).
    pub header_bytes: usize,
    /// The whole frame-header OBU (header + size + payload) in AU coordinates:
    /// type 3 for split header/tile-group pictures, the frame OBU (type 6)
    /// otherwise. A Vulkan submit points `frame_header_offset` at it.
    pub header_obu_range: Range<usize>,
    pub use_superres: bool,
    pub is_filter_switchable: bool,
    pub allow_high_precision_mv: bool,
    pub is_motion_mode_switchable: bool,
    pub use_ref_frame_mvs: bool,
    pub disable_frame_end_update_cdf: bool,
    pub allow_warped_motion: bool,
    pub reduced_tx_set: bool,
    pub reference_select: bool,
    pub skip_mode_present: bool,
    /// Mirrored so the std flag can be set faithfully; the removal-time
    /// values themselves have no std-picture-info field (decoder-model
    /// sequences are rejected by the parser guard upstream anyway).
    pub buffer_removal_time_present_flag: bool,
    /// Raw `interpolation_filter` discriminant (std order).
    pub interpolation_filter: u32,
    /// Raw resolved `TxMode` discriminant.
    pub tx_mode: u32,
    /// `skip_mode_frame[0..2]` as resolved (ref-type discriminants).
    pub skip_mode_frame: [u8; 2],
    /// Parser's `superres_denom` (coded denominator + 8; 8 when unused).
    pub superres_denom: u32,
    /// `ref_frame_sign_bias[0..7]` per reference *name* (current-vs-ref
    /// relation, as the parser computes it).
    pub ref_frame_sign_bias: [bool; 8],
    pub delta_q_present: bool,
    pub delta_q_res: u32,
    pub diff_uv_delta: bool,
    pub using_qmatrix: bool,
    pub qm_y: u32,
    pub qm_u: u32,
    pub qm_v: u32,
    pub delta_q_y_dc: i32,
    pub delta_q_u_dc: i32,
    pub delta_q_u_ac: i32,
    pub delta_q_v_dc: i32,
    pub delta_q_v_ac: i32,
    pub loop_filter: Av1LoopFilterInfo,
    pub segmentation: Av1SegmentationInfo,
    pub cdef: Av1CdefInfo,
    pub loop_restoration: Av1LoopRestorationInfo,
    pub global_motion: Av1GlobalMotionInfo,
    pub film_grain: Av1FilmGrainInfo,
}

impl Av1FrameInfo {
    /// Only a coded keyframe replacing the entire DPB can recover after a
    /// dropped reference. Hidden keyframes can refresh a subset of slots.
    pub fn is_recovery_point(&self) -> bool {
        !self.show_existing_frame
            && self.frame_type == Av1FrameType::KeyFrame
            && self.refresh_frame_flags == 0xff
    }
}

/// Everything parsed from one AV1 coded picture: the sequence parameters in
/// force, the frame-header fields, every tile group with per-tile ranges,
/// and `slice_ranges` — the tile-group OBU byte ranges in the access unit a
/// hardware submit consumes (whole OBUs; for a frame OBU, its tile-data
/// subrange).
#[derive(Clone, Debug, PartialEq)]
pub struct Av1PictureInfo {
    pub codec: Codec,
    /// Active sequence parameters (cloned from the parser's cache).
    pub params: Av1SeqParams,
    pub frame: Av1FrameInfo,
    /// One group with one tile is common. Larger grids and split groups
    /// spill independently, without a second limit on legal tile counts.
    pub tile_groups: SmallVec<[Av1TileGroupInfo; 1]>,
    /// Tile-group OBU byte ranges in the AU, in order (mirrors
    /// `tile_groups[i].obu_range` for submit-buffer slicing).
    pub slice_ranges: SmallVec<[Range<usize>; 1]>,
    /// Dynamic HDR metadata from the AV1 metadata OBUs preceding this picture.
    pub sei: crate::native_decode::SeiMetadata,
}

/// H.264 `pred_weight_table( )` (§7.3.3.2), mirrored verbatim from cros-codecs
/// (32 entries; `luma_offset_l1` keeps cros's `i16` width, the others its `i8`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct H264PredWeightTable {
    pub luma_log2_weight_denom: u8,
    pub chroma_log2_weight_denom: u8,
    pub luma_weight_l0: [i16; 32],
    pub luma_offset_l0: [i8; 32],
    pub chroma_weight_l0: [[i16; 2]; 32],
    pub chroma_offset_l0: [[i8; 2]; 32],
    pub luma_weight_l1: [i16; 32],
    pub luma_offset_l1: [i16; 32],
    pub chroma_weight_l1: [[i16; 2]; 32],
    pub chroma_offset_l1: [[i8; 2]; 32],
}

/// One slice's location and header extent inside its access unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SliceInfo {
    /// The slice NAL payload range (NAL header byte included) in the access unit. Phase 2
    /// feeds hardware decoders from exactly this range.
    pub nal_range: Range<usize>,
    /// This slice's own type. Slices of one picture may mix them.
    pub slice_type: SliceKind,
    /// `first_mb_in_slice` from the slice header; 0 marks a picture's first slice.
    pub first_mb_in_slice: u32,
    /// Slice header size in RBSP bits, behind the NAL header byte (cros-codecs accounting).
    pub header_bit_size: usize,
    /// Emulation-prevention bytes inside the slice header, as counted by the parser. The
    /// slice *data* of this NAL starts `ceil(header_bit_size / 8)` RBSP bytes plus these
    /// bytes after the NAL header byte; Phase 2 recomputes the exact feeding offset.
    pub header_emulation_prevention_bytes: usize,
    /// `direct_spatial_mv_pred_flag` from this slice's header (B slices).
    pub direct_spatial_mv_pred_flag: bool,
    /// `cabac_init_idc` from this slice's header (0 when CABAC init is not signalled).
    pub cabac_init_idc: u8,
    /// `slice_qp_delta` syntax value.
    pub slice_qp_delta: i8,
    /// `disable_deblocking_filter_idc` from this slice's header.
    pub disable_deblocking_filter_idc: u8,
    /// `slice_alpha_c0_offset_div2` syntax value.
    pub slice_alpha_c0_offset_div2: i8,
    /// `slice_beta_offset_div2` syntax value.
    pub slice_beta_offset_div2: i8,
    /// `field_pic_flag` from this slice's header (false for frame pictures).
    pub field_pic_flag: bool,
    /// `bottom_field_flag` from this slice's header.
    pub bottom_field_flag: bool,
    /// This slice's resolved pred-weight table, present only when weighted
    /// prediction applies to it (P/SP with `weighted_pred_flag`, or B with
    /// `weighted_bipred_idc == 1`); the values a session builder mirrors onto
    /// its slice parameters.
    pub pred_weight_table: Option<H264PredWeightTable>,
}

/// One `memory_management_control_operation` (H.264 table 7-9), normalised. Field meaning
/// follows `operation` exactly as in the spec; `dpb` resolves the pic_num-relative fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MmcoOp {
    /// 1..=6.
    pub operation: u8,
    /// Ops 1 and 3: the marked picture's PicNum is the current PicNum minus this value minus 1.
    pub difference_of_pic_nums_minus1: u32,
    /// Op 2: `LongTermPicNum` of the long-term picture to unmark.
    pub long_term_pic_num: u32,
    /// Ops 3 and 6: long-term frame index to assign.
    pub long_term_frame_idx: u32,
    /// Ops 4 and 5: `max_long_term_frame_idx_plus1` carried by the operation.
    pub max_long_term_frame_idx_plus1: u32,
}

/// Decoded reference picture marking (H.264 §7.3.3.3) for one picture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefMarking {
    /// `adaptive_ref_pic_marking_mode_flag`: false selects sliding-window (mode 0) marking,
    /// true applies `ops` in order (mode 1).
    pub adaptive: bool,
    /// IDR only: prior pictures produce no output before this one.
    pub no_output_of_prior_pics_flag: bool,
    /// IDR only: this picture is marked long-term with index 0 instead of short-term.
    pub long_term_reference_flag: bool,
    /// Mode 1 operations in signalled order; empty in mode 0.
    pub ops: Vec<MmcoOp>,
}

/// One `modification_of_pic_nums_idc` entry (H.264 §7.3.3.2), carried through for Phase 2
/// list construction; Phase 1's DPB builds default lists only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RefPicListModification {
    pub modification_of_pic_nums_idc: u32,
    pub abs_diff_pic_num_minus1: u32,
    pub long_term_pic_num: u32,
}

/// Everything parsed from one coded picture: the session parameters in force, the picture's
/// identity for the DPB (`frame_num`/`poc`), slice layout, reference marking and the explicit
/// reference inputs (active ref counts and list modifications) a hardware session needs, so
/// the DPB can invalidate ranges on packet loss with Moonlight RFI semantics.
#[derive(Clone, Debug, PartialEq)]
pub struct PictureInfo {
    pub codec: Codec,
    /// Active codec parameters (cloned from the parser's cache; cheap and small).
    pub params: CodecParams,
    /// H.264 `frame_num` syntax value; HEVC/AV1 gain their own identity field in Phase 2.
    pub frame_num: u32,
    /// Full picture order count (top field for frame pictures; see `poc` module).
    pub poc: i32,
    /// POC least significant bits as signalled (type 0) or the low bits of `poc`.
    pub poc_lsb: u32,
    /// POC most significant bits (type 0 derivation; 0 for types 1/2 by construction).
    pub poc_msb: i32,
    /// `delta_pic_order_cnt_bottom`: bottom field POC minus top field POC (0 for frames
    /// without the PPS flag).
    pub delta_poc_bottom: i32,
    pub slice_type: SliceKind,
    pub is_idr: bool,
    /// `idr_pic_id`, meaningful only when `is_idr` (kept for session params).
    pub idr_pic_id: u16,
    /// `nal_ref_idc` of the picture's slices; 0 marks a non-reference picture.
    pub nal_ref_idc: u8,
    /// Whether the picture is kept as a reference (`nal_ref_idc != 0`).
    pub is_reference: bool,
    pub ref_marking: RefMarking,
    /// Active reference counts from the first slice header (+1 applied).
    pub num_ref_idx_l0_active: u8,
    pub num_ref_idx_l1_active: u8,
    pub ref_list_modification_l0: Vec<RefPicListModification>,
    pub ref_list_modification_l1: Vec<RefPicListModification>,
    /// Whether another slice has a different type or reference lists than the fields above.
    pub slices_differ: bool,
    /// Every slice of the picture, in decoding order (bounded by the parser).
    pub slices: Vec<SliceInfo>,
    /// Dynamic HDR metadata found in this access unit's SEI/RPU payloads.
    pub sei: crate::native_decode::SeiMetadata,
}

/// Why an access unit did not parse into a `PictureInfo`. Malformed input is an error value,
/// never a panic, so a damaged stream degrades into a dropped picture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseError {
    /// The unified H.264-shaped parser does not carry this codec (HEVC goes
    /// through `hevc::HevcParser`, AV1 through `av1::Av1Parser`, each with its
    /// own picture shape).
    UnsupportedPhase1(Codec),
    /// No slice NAL unit (hence no picture) in the access unit.
    NoVclNal,
    /// A slice references SPS/PPS that no earlier NAL unit defined.
    MissingParameterSets,
    /// The bitstream itself is malformed (message from the underlying parser).
    Malformed(String),
    /// A valid stream that uses what the native decoders do not decode.
    Unsupported(&'static str),
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPhase1(codec) => {
                write!(f, "{codec:?} native parsing is not wired in yet (Phase 1)")
            }
            Self::NoVclNal => write!(f, "no slice NAL unit in access unit"),
            Self::MissingParameterSets => write!(f, "slice without SPS/PPS"),
            Self::Malformed(why) => write!(f, "malformed access unit: {why}"),
            Self::Unsupported(what) => write!(f, "{what} is not decoded natively"),
        }
    }
}

impl std::error::Error for ParseError {}
