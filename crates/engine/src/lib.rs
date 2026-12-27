//! GlassDB storage engine.
//!
//! This crate is platform independent and must keep compiling for
//! `wasm32-unknown-unknown`.

/// Returns the version of the engine, as declared in its Cargo manifest.
pub fn engine_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Liveness check used by the frontends to confirm the engine is reachable.
pub fn ping() -> &'static str {
    "pong"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_version_matches_release() {
        assert_eq!(engine_version(), "0.0.1");
    }

    #[test]
    fn ping_answers_pong() {
        assert_eq!(ping(), "pong");
    }
}
