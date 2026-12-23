#![allow(non_camel_case_types)]

#[macro_use]
extern crate num_derive;
extern crate num_traits;

#[cfg(windows)] // KARVUS
pub mod bindings;
#[cfg(windows)]
pub use bindings::{
    errors::{AsioError, LoadDriverError},
    *,
};
