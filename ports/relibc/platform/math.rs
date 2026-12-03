//! What `<math.h>`'s classification macros call.
//!
//! The header is openlibm's, whose `isnan`, `isinf`, `isfinite`,
//! `isnormal`, `signbit` and `fpclassify` are macros over these
//! functions; the math functions themselves are relibc's own (the `libm`
//! crate), which has none of them. Not the `long double` ones: Rust has
//! no type for it.

use core::ffi::{c_double, c_float, c_int};
use core::num::FpCategory;

// The classes of `fpclassify`, as openlibm's header numbers them.
const FP_INFINITE: c_int = 0x01;
const FP_NAN: c_int = 0x02;
const FP_NORMAL: c_int = 0x04;
const FP_SUBNORMAL: c_int = 0x08;
const FP_ZERO: c_int = 0x10;

fn class(category: FpCategory) -> c_int {
    match category {
        FpCategory::Infinite => FP_INFINITE,
        FpCategory::Nan => FP_NAN,
        FpCategory::Normal => FP_NORMAL,
        FpCategory::Subnormal => FP_SUBNORMAL,
        FpCategory::Zero => FP_ZERO,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn __fpclassifyd(x: c_double) -> c_int {
    class(x.classify())
}

#[unsafe(no_mangle)]
pub extern "C" fn __fpclassifyf(x: c_float) -> c_int {
    class(x.classify())
}

#[unsafe(no_mangle)]
pub extern "C" fn __isfinite(x: c_double) -> c_int {
    x.is_finite() as c_int
}

#[unsafe(no_mangle)]
pub extern "C" fn __isfinitef(x: c_float) -> c_int {
    x.is_finite() as c_int
}

#[unsafe(no_mangle)]
pub extern "C" fn __isinff(x: c_float) -> c_int {
    x.is_infinite() as c_int
}

#[unsafe(no_mangle)]
pub extern "C" fn __isnanf(x: c_float) -> c_int {
    x.is_nan() as c_int
}

#[unsafe(no_mangle)]
pub extern "C" fn __isnormal(x: c_double) -> c_int {
    x.is_normal() as c_int
}

#[unsafe(no_mangle)]
pub extern "C" fn __isnormalf(x: c_float) -> c_int {
    x.is_normal() as c_int
}

#[unsafe(no_mangle)]
pub extern "C" fn __signbit(x: c_double) -> c_int {
    x.is_sign_negative() as c_int
}

#[unsafe(no_mangle)]
pub extern "C" fn __signbitf(x: c_float) -> c_int {
    x.is_sign_negative() as c_int
}
