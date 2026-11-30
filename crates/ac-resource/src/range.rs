//! Scalar interval domain: ranges over mathematical integers.
//!
//! A [`ScalarRange`] is `[lo, hi]` where each endpoint is `Option<i128>`;
//! `None` means unbounded in that direction (used for `u128`'s upper end
//! and for genuinely unknown magnitudes). `empty` marks the bottom element
//! (unreachable path). All arithmetic is outward-rounded: any `i128`
//! overflow widens the affected endpoint to unbounded rather than
//! narrowing, so the domain can never produce an unsound bound
//! (design doc §7.1 "安全な外向き丸め").
//!
//! Endpoint `None` is *not* the same as "unknown sign": a range
//! `[None, None]` is the full mathematical integers, while a type-derived
//! range always carries the sign information the type guarantees (e.g.
//! `usize` is `[0, +inf)`).

use ac_frontend::IntTy;

/// An integer interval `[lo, hi]`, either possibly unbounded, or empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScalarRange {
    /// Lower endpoint; `None` = unbounded below.
    pub lo: Option<i128>,
    /// Upper endpoint; `None` = unbounded above.
    pub hi: Option<i128>,
    /// Whether the range is empty (bottom / unreachable).
    pub empty: bool,
}

impl ScalarRange {
    /// The empty (bottom) range.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            lo: None,
            hi: None,
            empty: true,
        }
    }

    /// The full mathematical-integer range.
    #[must_use]
    pub const fn full() -> Self {
        Self {
            lo: None,
            hi: None,
            empty: false,
        }
    }

    /// A single-point range.
    #[must_use]
    pub const fn point(value: i128) -> Self {
        Self {
            lo: Some(value),
            hi: Some(value),
            empty: false,
        }
    }

    /// `[lo, hi]`; `None` endpoints are unbounded. Normalizes inverted or
    /// empty input to [`ScalarRange::empty`].
    #[must_use]
    pub fn between(lo: Option<i128>, hi: Option<i128>) -> Self {
        if let (Some(l), Some(h)) = (lo, hi) {
            if l > h {
                return Self::empty();
            }
        }
        Self {
            lo,
            hi,
            empty: false,
        }
    }

    /// The range of values representable by `ty`, mapped into `i128`
    /// endpoints. `u128`'s upper end exceeds `i128::MAX`, so its `hi` is
    /// `None` (unbounded) — still sound, just coarser.
    #[must_use]
    pub fn of_type(ty: IntTy) -> Self {
        match ty {
            IntTy::I8 => Self::between(Some(i128::from(i8::MIN)), Some(i128::from(i8::MAX))),
            IntTy::I16 => Self::between(Some(i128::from(i16::MIN)), Some(i128::from(i16::MAX))),
            IntTy::I32 => Self::between(Some(i128::from(i32::MIN)), Some(i128::from(i32::MAX))),
            IntTy::I64 | IntTy::Isize => {
                Self::between(Some(i128::from(i64::MIN)), Some(i128::from(i64::MAX)))
            }
            IntTy::I128 => Self::between(Some(i128::MIN), Some(i128::MAX)),
            IntTy::U8 => Self::between(Some(0), Some(i128::from(u8::MAX))),
            IntTy::U16 => Self::between(Some(0), Some(i128::from(u16::MAX))),
            IntTy::U32 => Self::between(Some(0), Some(i128::from(u32::MAX))),
            IntTy::U64 | IntTy::Usize => Self::between(Some(0), Some(i128::from(u64::MAX))),
            IntTy::U128 => Self::between(Some(0), None),
        }
    }

    /// Whether the range is the bottom element.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.empty
    }

    /// Whether the range is a single point.
    #[must_use]
    pub fn is_point(&self) -> bool {
        !self.empty && self.lo.is_some() && self.lo == self.hi
    }

    /// The point value, when [`ScalarRange::is_point`].
    #[must_use]
    pub fn point_value(&self) -> Option<i128> {
        if self.is_point() { self.lo } else { None }
    }

    /// Whether `v` is inside the range.
    #[must_use]
    pub fn contains(&self, v: i128) -> bool {
        if self.empty {
            return false;
        }
        self.lo.is_none_or(|lo| v >= lo) && self.hi.is_none_or(|hi| v <= hi)
    }

    /// Whether every element is `>= 0`.
    #[must_use]
    pub fn is_nonnegative(&self) -> bool {
        !self.empty && self.lo.is_none_or(|lo| lo >= 0)
    }

    /// Whether the range certainly contains a negative value.
    #[must_use]
    pub fn may_be_negative(&self) -> bool {
        !self.empty && self.lo.is_none_or(|lo| lo < 0)
    }

    /// Join (convex hull) of two ranges — the may-analysis merge.
    #[must_use]
    pub fn join(&self, other: &Self) -> Self {
        if self.empty {
            return other.clone();
        }
        if other.empty {
            return self.clone();
        }
        Self {
            lo: match (self.lo, other.lo) {
                (Some(a), Some(b)) => Some(a.min(b)),
                _ => None,
            },
            hi: match (self.hi, other.hi) {
                (Some(a), Some(b)) => Some(a.max(b)),
                _ => None,
            },
            empty: false,
        }
    }

    /// Intersection of two ranges.
    #[must_use]
    pub fn meet(&self, other: &Self) -> Self {
        if self.empty || other.empty {
            return Self::empty();
        }
        let lo = match (self.lo, other.lo) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };
        let hi = match (self.hi, other.hi) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };
        Self::between(lo, hi)
    }

    /// `self + other` with outward rounding on `i128` overflow.
    #[must_use]
    pub fn add(&self, other: &Self) -> Self {
        if self.empty || other.empty {
            return Self::empty();
        }
        Self::between(add_opt(self.lo, other.lo), add_opt(self.hi, other.hi))
    }

    /// `self - other` with outward rounding.
    #[must_use]
    pub fn sub(&self, other: &Self) -> Self {
        if self.empty || other.empty {
            return Self::empty();
        }
        Self::between(sub_opt(self.lo, other.hi), sub_opt(self.hi, other.lo))
    }

    /// `self * other` interval product with outward rounding.
    ///
    /// Uses extended endpoints (`-inf`/`+inf`) so unbounded inputs
    /// propagate only in the directions the signs actually allow; an
    /// `i128` overflow in a finite product widens that side to unbounded.
    #[must_use]
    pub fn mul(&self, other: &Self) -> Self {
        if self.empty || other.empty {
            return Self::empty();
        }
        let a_lo = Ext::lo(self.lo);
        let a_hi = Ext::hi(self.hi);
        let b_lo = Ext::lo(other.lo);
        let b_hi = Ext::hi(other.hi);
        let mut lo = Ext::PInf;
        let mut hi = Ext::NInf;
        for a in [a_lo, a_hi] {
            for b in [b_lo, b_hi] {
                match mul_ext(a, b) {
                    Ext::Both => return Self::full(),
                    p => {
                        if ext_lt(p, lo) {
                            lo = p;
                        }
                        if ext_lt(hi, p) {
                            hi = p;
                        }
                    }
                }
            }
        }
        Self::between(lo.to_lo(), hi.to_hi())
    }

    /// Floor-division interval `self / other` (`other` must be `> 0`
    /// throughout, else the result is unbounded). Outward rounding.
    ///
    /// `floor(a/b)` is nondecreasing in `a` and nonincreasing in `b` for
    /// `b > 0`, so the minimum sits at `(lo_a, hi_b)` and the maximum at
    /// `(hi_a, lo_b)`. Unbounded endpoints widen the matching side.
    #[must_use]
    pub fn div_floor_pos(&self, other: &Self) -> Self {
        if self.empty || other.empty {
            return Self::empty();
        }
        // Denominator must be strictly positive on the whole range.
        match other.lo {
            Some(dlo) if dlo > 0 => {}
            _ => return Self::full(),
        }
        let lo = match (self.lo, other.hi) {
            (Some(a), Some(b)) => floor_div_i128(a, b),
            // Unbounded numerator below or denominator above pushes the
            // quotient without bound on the low side.
            _ => None,
        };
        let hi = match (self.hi, other.lo) {
            (Some(a), Some(b)) => floor_div_i128(a, b),
            _ => None,
        };
        Self::between(lo, hi)
    }

    /// Widen `self` to the full range of `ty` (join with type bounds).
    #[must_use]
    pub fn widen_to_type(&self, ty: IntTy) -> Self {
        self.join(&Self::of_type(ty))
    }
}

/// `a + b`; `None` when either side is unbounded *or* the sum overflows
/// `i128` (overflow widens that endpoint to unbounded — outward rounding).
fn add_opt(a: Option<i128>, b: Option<i128>) -> Option<i128> {
    match (a, b) {
        (Some(x), Some(y)) => x.checked_add(y),
        _ => None,
    }
}

/// `a - b` with the same unbounded-propagation rule.
fn sub_opt(a: Option<i128>, b: Option<i128>) -> Option<i128> {
    match (a, b) {
        (Some(x), Some(y)) => x.checked_sub(y),
        _ => None,
    }
}

/// Extended endpoint for interval multiplication: `-inf`, a finite
/// `i128`, `+inf`, or `Both` (`-inf * +inf`, unordered — poisons the whole
/// product to the full range).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ext {
    NInf,
    V(i128),
    PInf,
    Both,
}

impl Ext {
    fn lo(opt: Option<i128>) -> Self {
        opt.map_or(Self::NInf, Self::V)
    }

    fn hi(opt: Option<i128>) -> Self {
        opt.map_or(Self::PInf, Self::V)
    }

    /// Converts an extended *minimum* candidate back to `Option<i128>`.
    fn to_lo(self) -> Option<i128> {
        match self {
            Self::V(v) => Some(v),
            _ => None,
        }
    }

    /// Converts an extended *maximum* candidate back to `Option<i128>`.
    fn to_hi(self) -> Option<i128> {
        match self {
            Self::V(v) => Some(v),
            _ => None,
        }
    }
}

fn ext_lt(a: Ext, b: Ext) -> bool {
    fn rank(e: Ext) -> i8 {
        match e {
            Ext::NInf => 0,
            Ext::V(_) => 1,
            Ext::PInf | Ext::Both => 2,
        }
    }
    match (a, b) {
        (Ext::V(x), Ext::V(y)) => x < y,
        _ => rank(a) < rank(b),
    }
}

/// Extended-endpoint product. `Both` (`-inf * +inf`) is unordered and
/// forces the caller to widen to the full range.
#[allow(clippy::many_single_char_names)] // interval endpoint algebra uses x/y/v conventionally
fn mul_ext(a: Ext, b: Ext) -> Ext {
    use Ext::{Both, NInf, PInf, V};
    fn sign_of(e: Ext) -> i8 {
        match e {
            Ext::NInf => -1,
            // Infinite endpoints carry a definite sign; only finite
            // zero (and `Both`, handled below) is signless (issue #241:
            // `PInf` used to fall through to `_ => 0`, so e.g.
            // `[0, +inf) * (-inf, +inf)` collapsed to `point(0)`).
            Ext::PInf => 1,
            Ext::V(x) if x < 0 => -1,
            Ext::V(x) if x > 0 => 1,
            _ => 0,
        }
    }
    // `Both` is unordered — it poisons the product regardless of the
    // other operand's sign (issue #241: the early `sign == 0` return
    // below used to swallow `Both` into `V(0)`).
    if matches!(a, Both) || matches!(b, Both) {
        return Both;
    }
    let sa = sign_of(a);
    let sb = sign_of(b);
    if sa == 0 || sb == 0 {
        return V(0);
    }
    let pos = sa == sb;
    match (a, b) {
        (V(x), V(y)) => match x.checked_mul(y) {
            Some(p) => V(p),
            None => {
                if pos {
                    PInf
                } else {
                    NInf
                }
            }
        },
        (NInf, NInf) | (PInf, PInf) => PInf,
        (NInf, PInf) | (PInf, NInf) | (Both, _) | (_, Both) => Both,
        // Infinite × finite: same sign → +inf, opposite → -inf.
        (NInf | PInf, V(_)) | (V(_), NInf | PInf) => {
            if pos {
                PInf
            } else {
                NInf
            }
        }
    }
}

/// `i128` floor division (Rust `/` truncates toward zero).
#[must_use]
pub fn floor_div_i128(a: i128, b: i128) -> Option<i128> {
    if b == 0 {
        return None;
    }
    let q = a / b;
    if (a % b != 0) && ((a < 0) != (b < 0)) {
        q.checked_sub(1)
    } else {
        Some(q)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_and_meet() {
        let a = ScalarRange::between(Some(0), Some(10));
        let b = ScalarRange::between(Some(5), None);
        assert_eq!(a.join(&b), ScalarRange::between(Some(0), None));
        assert_eq!(a.meet(&b), ScalarRange::between(Some(5), Some(10)));
        assert_eq!(
            a.meet(&ScalarRange::between(Some(20), Some(30))),
            ScalarRange::empty()
        );
    }

    #[test]
    fn add_overflow_widens() {
        let big = ScalarRange::between(Some(i128::MAX - 1), Some(i128::MAX));
        let one = ScalarRange::point(5);
        let r = big.add(&one);
        assert_eq!(r.hi, None, "overflow must widen, not wrap");
    }

    /// Regression for issue #241: `mul_ext` used to treat `+inf` as
    /// signless, so products like `[0, +inf) * (-inf, +inf)` collapsed
    /// to `point(0)` — an unsound finite bound.
    #[test]
    fn mul_unbounded_endpoints_do_not_collapse_to_zero() {
        let nonneg_unbounded = ScalarRange::between(Some(0), None);
        assert_eq!(
            nonneg_unbounded.mul(&ScalarRange::full()),
            ScalarRange::full(),
            "[0, +inf) * R must be unbounded, not point(0)"
        );
        // +inf * negative finite widens downward.
        let neg = ScalarRange::between(None, Some(-1));
        let r = ScalarRange::between(Some(1), None).mul(&neg);
        assert_eq!(r, ScalarRange::full());
        // Finite × unbounded still works.
        let two = ScalarRange::point(2);
        assert_eq!(
            two.mul(&ScalarRange::between(Some(3), None)),
            ScalarRange::between(Some(6), None)
        );
    }

    #[test]
    fn type_ranges() {
        assert_eq!(
            ScalarRange::of_type(IntTy::U8),
            ScalarRange::between(Some(0), Some(255))
        );
        assert_eq!(ScalarRange::of_type(IntTy::U128).hi, None);
        assert_eq!(ScalarRange::of_type(IntTy::I8).lo, Some(-128));
    }

    #[test]
    fn floor_div() {
        assert_eq!(floor_div_i128(-7, 2), Some(-4));
        assert_eq!(floor_div_i128(7, 2), Some(3));
        assert_eq!(floor_div_i128(1, 0), None);
    }
}
