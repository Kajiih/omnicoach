//! Non-empty collections of validation errors implementing [`std::error::Error`].

use std::fmt;
use std::ops::Deref;

/// A non-empty list of errors returned by a fallible constructor.
///
/// Wraps `Vec<E>` so callers can propagate multi-error failures with `?` (into
/// `Box<dyn std::error::Error>` or `anyhow::Error`) while still inspecting every violation via
/// slice indexing, iteration, or [`Self::into_vec`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Errors<E>(Vec<E>);

impl<E> Errors<E> {
    /// Wraps a non-empty list of errors.
    pub(crate) fn new(errors: Vec<E>) -> Self {
        debug_assert!(!errors.is_empty(), "Errors must contain at least one error");
        Self(errors)
    }

    /// The errors as a slice.
    #[must_use]
    pub fn as_slice(&self) -> &[E] {
        &self.0
    }

    /// Unwraps the inner `Vec<E>`.
    #[must_use]
    pub fn into_vec(self) -> Vec<E> {
        self.0
    }
}

impl<E> Deref for Errors<E> {
    type Target = [E];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<E> AsRef<[E]> for Errors<E> {
    fn as_ref(&self) -> &[E] {
        &self.0
    }
}

impl<E> IntoIterator for Errors<E> {
    type Item = E;
    type IntoIter = std::vec::IntoIter<E>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

impl<'a, E> IntoIterator for &'a Errors<E> {
    type Item = &'a E;
    type IntoIter = std::slice::Iter<'a, E>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl<E: fmt::Display> fmt::Display for Errors<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, error) in self.0.iter().enumerate() {
            if index > 0 {
                formatter.write_str("\n")?;
            }
            write!(formatter, "{error}")?;
        }
        Ok(())
    }
}

impl<E: std::error::Error> std::error::Error for Errors<E> {}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
    #[error("boom: {0}")]
    struct DummyError(&'static str);

    #[test]
    fn display_joins_multiple_errors_with_newlines_and_omits_source() {
        let single = Errors::new(vec![DummyError("one")]);
        let multi = Errors::new(vec![DummyError("first"), DummyError("second")]);

        assert_eq!(single.to_string(), "boom: one");
        assert_eq!(multi.to_string(), "boom: first\nboom: second");
        assert!(multi.source().is_none());
    }

    #[test]
    fn slice_ref_and_iterator_conversions_preserve_order() {
        let errors = Errors::new(vec![DummyError("a"), DummyError("b")]);
        let borrowed: Vec<&str> = (&errors).into_iter().map(|error| error.0).collect();

        assert_eq!(errors.as_slice(), errors.as_ref());
        assert_eq!(borrowed, ["a", "b"]);
        assert_eq!(
            errors.clone().into_vec(),
            [DummyError("a"), DummyError("b")]
        );
        assert_eq!(errors.into_iter().count(), 2);
    }

    #[test]
    fn question_mark_converts_into_boxed_error() {
        fn fallible() -> Result<(), Box<dyn Error>> {
            Err(Errors::new(vec![DummyError("failed")]))?;
            Ok(())
        }

        assert_eq!(fallible().unwrap_err().to_string(), "boom: failed");
    }
}
