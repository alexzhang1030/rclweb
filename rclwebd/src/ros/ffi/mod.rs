//! Raw serialized-only rcl FFI surface.
//!
//! Jazzy uses vendored bindings; Humble is generated from its installed headers.
//! Message/service/action typesupport is resolved at runtime via dlopen
//! ([`super::typesupport`]); R1 static demo links are gone (R3-04 / ADR 0006).

#![allow(unsafe_code)]

#[cfg(not(rclwebd_humble_bindings))]
pub mod bindings;

#[cfg(rclwebd_humble_bindings)]
#[allow(
  non_upper_case_globals,
  non_camel_case_types,
  non_snake_case,
  dead_code,
  clippy::all,
  missing_docs
)]
pub mod bindings {
  include!(concat!(env!("OUT_DIR"), "/rcl-bindings.rs"));
}
