// SPDX-License-Identifier: MIT

mod color;
#[cfg(feature = "icc")]
pub mod icc;
#[cfg(feature = "icc")]
pub mod icc_output;
#[cfg(feature = "icc")]
pub mod icc_vcgt;
mod lut;
mod matcher;
mod oklab;
mod resolver;

#[cfg(test)]
mod tests;

pub use kylver_tokens::hdr::*;

pub use self::color::{
    BT2020_PRIMARIES, Bt2390Range, ChromaticityXy, ColorPrimaries, D65_WHITE, DISPLAY_P3_PRIMARIES,
    GamutCompressionTarget, GamutMappingIntent, HlgDisplayRange, LuminanceRange, Mat3, Oklab,
    PQ_MAX_NITS, REC709_PRIMARIES, bradford_adapt_xyz_matrix, bt1886_k, bt2020_to_oklab,
    bt2020_to_rec709_matrix, bt2390_eetf_nits, bt2390_eetf_nits_with_black,
    compress_bt2020_to_gamut, decode_bt1886_scalar, decode_sdr_eotf_rgb, decode_sdr_eotf_scalar,
    display_p3_to_bt2020_matrix, encode_sdr_oetf_rgb, encode_sdr_oetf_scalar,
    hlg_apply_black_lift_signal, hlg_black_lift_beta, hlg_ootf_nits_rgb, identity_mat3,
    invert_mat3, kelvin_to_xy, linear_to_pq, linear_to_pq_unclamped, mul_mat3, mul_mat3_vec3,
    night_light_bt2020_matrix, pq_to_linear, primaries_to_bt2020_matrix, primaries_to_xyz_matrix,
    rec709_to_bt2020_matrix, sdr_gamut_to_bt2020_matrix,
};
#[cfg(feature = "icc")]
pub use self::icc::{
    CompiledIccProfile, ICC_D50_WHITE_XYZ, ICC_LUT_3D_SIZE, ICC_TRC_TABLE_LEN, IccLut3d,
    IccMatrixTrc, IccParseError, IccProfileClass, IccTransform, IccVersion, MAX_ICC_BAD_SIZE_BYTES,
    MAX_ICC_SUPPORTED_BYTES, parse_icc_profile,
};
#[cfg(feature = "icc")]
pub use self::icc_output::{
    CompiledOutputIccProfile, IccProfileMetadata, OutputIccCacheKey, OutputIccLutCache,
    OutputIccPolarity, compile_output_icc_profile, compile_output_icc_with_progress,
    default_output_icc_lut_size, parse_icc_metadata, synthesize_edid_icc_v4,
};
#[cfg(feature = "icc")]
pub use self::icc_vcgt::{VcgtCurves, parse_vcgt_tag};
pub use self::lut::{
    CubeLut, CubeLutParts, CubeOutputBounds, CubeParseError, MAX_CUBE_FILE_BYTES, MAX_LUT_1D_SIZE,
    MAX_LUT_3D_SIZE, MIN_DOMAIN_SPAN, MIN_LUT_1D_SIZE, MIN_LUT_3D_SIZE, ciede2000,
    ciede2000_xyz_d65, d65_reference_white_xyz, delta_e_itp, f32_to_f16_bits, parse_cube,
    parse_cube_with_bounds, xyz_to_itp, xyz_to_lab_d65,
};
pub use self::matcher::{
    RuleMatchRank, WindowMatchInput, find_winning_rule, glob_match_unicode, match_matcher,
    match_pattern, match_rule, output_scope_matches,
};
pub use self::resolver::{
    OutputEdidCalibration, SessionHdrOverride, effective_output_calibration,
    overlay_session_override, resolve_output_defaults, resolve_window_hdr,
};
