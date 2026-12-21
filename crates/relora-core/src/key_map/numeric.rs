//! The exact numeric form of a canonical key (see the
//! parent module for the comparison semantics it encodes).

/// An exact numeric key: NaN, an infinity, or a finite rational
/// `mantissa × 2^exponent` with an odd mantissa (zero is
/// mantissa 0, exponent 0, signless).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum NumericKey {
    /// NaN (equal to NaN, as in Postgres).
    Nan,
    /// Infinity; `true` for positive.
    Infinite(bool),
    /// Finite exact value.
    Finite {
        /// Odd mantissa (or zero).
        mantissa: i128,
        /// Binary exponent.
        exponent: i32,
    },
}

impl NumericKey {
    pub(crate) fn from_i128(value: i128) -> Self {
        Self::finite(value, 0)
    }

    pub(crate) fn from_u64(value: u64) -> Self {
        Self::finite(i128::from(value), 0)
    }

    pub(crate) fn from_f64(value: f64) -> Self {
        if value.is_nan() {
            return Self::Nan;
        }
        if value.is_infinite() {
            return Self::Infinite(value.is_sign_positive());
        }
        if value == 0.0 {
            return Self::finite(0, 0);
        }
        // Decompose IEEE 754 binary64: value = mantissa ×
        // 2^(unbiased_exponent - 52), with the implicit leading
        // bit for normals and none for subnormals.
        let bits = value.to_bits();
        let sign: i128 = if bits >> 63 == 1 { -1 } else { 1 };
        let exponent_field = i32::try_from((bits >> 52) & 0x7ff).unwrap_or(0);
        let fraction = i128::from(bits & ((1_u64 << 52) - 1));
        let (mantissa, exponent) = if exponent_field == 0 {
            (fraction, -1074)
        } else {
            (fraction | (1_i128 << 52), exponent_field - 1075)
        };
        Self::finite(sign * mantissa, exponent)
    }

    /// Normalizes a finite rational to odd-mantissa form.
    fn finite(mantissa: i128, exponent: i32) -> Self {
        if mantissa == 0 {
            return Self::Finite {
                mantissa: 0,
                exponent: 0,
            };
        }
        let trailing = mantissa.unsigned_abs().trailing_zeros();
        let trailing_i32 = i32::try_from(trailing).unwrap_or(0);
        Self::Finite {
            mantissa: mantissa >> trailing,
            exponent: exponent + trailing_i32,
        }
    }
}
