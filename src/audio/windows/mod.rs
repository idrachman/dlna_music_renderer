//! Windows output backends.
//!
//! WASAPI exclusive mode is always available; ASIO needs `--features asio`.
//! Further Windows drivers belong here, each implementing
//! [`OutputStream`](super::output::OutputStream) and registered in
//! [`output`](super::output).

#[cfg(feature = "asio")]
pub mod asio;
pub mod wasapi;
