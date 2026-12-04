//! Which SIMD instructions the processor offers.

/// Kernel sets, from plainest to fastest. Each needs the instructions of
/// the ones before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// Plain Rust, any processor.
    Scalar,
    /// SSSE3 and SSE4.1 (128-bit integer products).
    Sse41,
    /// AVX2, FMA and F16C (256-bit).
    Avx2,
    /// AVX-512 F, BW and VL (512-bit).
    Avx512,
    /// AVX-512 with VNNI (8-bit dot products in one instruction).
    Avx512Vnni,
}

impl Level {
    /// The best level this processor has.
    pub fn detect() -> Level {
        #[cfg(target_arch = "x86_64")]
        {
            if is_x86_feature_detected!("avx512f")
                && is_x86_feature_detected!("avx512bw")
                && is_x86_feature_detected!("avx512vl")
                && is_x86_feature_detected!("fma")
                && is_x86_feature_detected!("avx2")
                && is_x86_feature_detected!("f16c")
            {
                if is_x86_feature_detected!("avx512vnni") {
                    return Level::Avx512Vnni;
                }
                return Level::Avx512;
            }
            if is_x86_feature_detected!("avx2")
                && is_x86_feature_detected!("fma")
                && is_x86_feature_detected!("f16c")
            {
                return Level::Avx2;
            }
            if is_x86_feature_detected!("ssse3") && is_x86_feature_detected!("sse4.1") {
                return Level::Sse41;
            }
        }
        Level::Scalar
    }

    /// Every level, plainest first.
    pub const ALL: [Level; 5] = [
        Level::Scalar,
        Level::Sse41,
        Level::Avx2,
        Level::Avx512,
        Level::Avx512Vnni,
    ];
}
