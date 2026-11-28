// Test helpers outside #[test] fns are not covered by clippy.toml's
// allow-unwrap-in-tests.
#![allow(clippy::unwrap_used)]
