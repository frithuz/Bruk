//! Builder setters for the crate's `#[non_exhaustive]` structs, which other crates can't build with
//! struct literals.

/// Generates consuming `with_*` setters on a struct.
///
/// Each line is `setter(field): kind Type;`, where `kind` is one of:
///
/// - `into`: `field = value.into()`
/// - `exact`: `field = value` (numbers, and types where `Into` would get in the way of inference)
/// - `some`: `field = Some(value.into())`
/// - `some_exact`: `field = Some(value)`
/// - `push`: `field.push(value.into())`
/// - `extend`: `field.extend(values.into_iter().map(Into::into))`
macro_rules! setters {
    ($ty:ty { $($setter:ident($field:ident): $kind:ident $t:ty;)* }) => {
        impl $ty {
            $(setters!(@one $setter, $field, $kind, $t);)*
        }
    };
    (@one $setter:ident, $field:ident, into, $t:ty) => {
        #[doc = concat!("Sets `", stringify!($field), "`.")]
        #[must_use]
        pub fn $setter(mut self, value: impl Into<$t>) -> Self {
            self.$field = value.into();
            self
        }
    };
    (@one $setter:ident, $field:ident, exact, $t:ty) => {
        #[doc = concat!("Sets `", stringify!($field), "`.")]
        #[must_use]
        pub fn $setter(mut self, value: $t) -> Self {
            self.$field = value;
            self
        }
    };
    (@one $setter:ident, $field:ident, some, $t:ty) => {
        #[doc = concat!("Sets `", stringify!($field), "`.")]
        #[must_use]
        pub fn $setter(mut self, value: impl Into<$t>) -> Self {
            self.$field = Some(value.into());
            self
        }
    };
    (@one $setter:ident, $field:ident, some_exact, $t:ty) => {
        #[doc = concat!("Sets `", stringify!($field), "`.")]
        #[must_use]
        pub fn $setter(mut self, value: $t) -> Self {
            self.$field = Some(value);
            self
        }
    };
    (@one $setter:ident, $field:ident, push, $t:ty) => {
        #[doc = concat!("Adds one entry to `", stringify!($field), "`.")]
        #[must_use]
        pub fn $setter(mut self, value: impl Into<$t>) -> Self {
            self.$field.push(value.into());
            self
        }
    };
    (@one $setter:ident, $field:ident, extend, $t:ty) => {
        #[doc = concat!("Adds entries to `", stringify!($field), "`.")]
        #[must_use]
        pub fn $setter<I>(mut self, values: I) -> Self
        where
            I: IntoIterator,
            I::Item: Into<$t>,
        {
            self.$field.extend(values.into_iter().map(Into::into));
            self
        }
    };
}
