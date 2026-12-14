// SPDX-License-Identifier: AGPL-3.0-only
//! Two-variant enums that replace bool parameters, so call sites read `Force::Yes`, not `true`.

/// Declares `enum Name { Off, On }` with `is_on()` and `From<bool>` (for AST flags).
macro_rules! flag_enum {
    ($(#[$meta:meta])* $vis:vis enum $name:ident {
        $(#[$m0:meta])* $off:ident,
        $(#[$m1:meta])* $on:ident $(,)?
    }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        $vis enum $name {
            $(#[$m0])* $off,
            $(#[$m1])* $on,
        }
        impl $name {
            /// True for the second variant.
            #[allow(dead_code, reason = "not every flag is read through is_on")]
            $vis fn is_on(self) -> bool {
                self == Self::$on
            }
        }
        impl From<bool> for $name {
            // ohmyrust:allow RAW_BOOL_PARAM reason="From<bool> is the one place a bool becomes a named two-variant enum"
            fn from(b: bool) -> Self {
                if b { Self::$on } else { Self::$off }
            }
        }
    };
}
pub(crate) use flag_enum;
