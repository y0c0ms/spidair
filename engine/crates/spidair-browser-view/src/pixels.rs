//! Frame sizes on the wire. The fork may send a fractional size (a zoomed page's CSS size): it is rounded, so that one
//! such frame does not end the view. A size that is not a finite number in `u32` range is refused.

use serde::de::Error as _;
use serde::{Deserialize, Deserializer};

/// A size in pixels, rounded.
pub(crate) fn pixels<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    whole(f64::deserialize(d)?).map_err(D::Error::custom)
}

/// An optional size in pixels, rounded; absent or null is `None`.
pub(crate) fn pixels_opt<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u32>, D::Error> {
    Option::<f64>::deserialize(d)?
        .map(whole)
        .transpose()
        .map_err(D::Error::custom)
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is checked to be a whole number in u32's range first"
)]
fn whole(value: f64) -> Result<u32, String> {
    let rounded = value.round();
    if rounded.is_finite() && (0.0..=f64::from(u32::MAX)).contains(&rounded) {
        Ok(rounded as u32)
    } else {
        Err(format!("frame size {value} is not a pixel count"))
    }
}

#[cfg(test)]
mod tests {
    use super::whole;

    #[test]
    fn a_fractional_size_is_rounded_and_a_wild_one_refused() {
        assert_eq!(whole(1536.8), Ok(1537));
        assert_eq!(whole(864.4), Ok(864));
        assert_eq!(whole(0.0), Ok(0));
        assert_eq!(whole(f64::from(u32::MAX)), Ok(u32::MAX));
        for wild in [-1.0, f64::from(u32::MAX) + 1.0, f64::NAN, f64::INFINITY] {
            assert!(whole(wild).is_err(), "{wild}");
        }
    }
}
