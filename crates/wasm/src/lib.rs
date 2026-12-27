//! Thin `wasm-bindgen` layer over the GlassDB engine.

use wasm_bindgen::prelude::wasm_bindgen;

/// Returns the engine version.
#[wasm_bindgen]
pub fn engine_version() -> String {
    glassdb_engine::engine_version().to_owned()
}

/// Liveness check that round-trips through the engine.
#[wasm_bindgen]
pub fn ping() -> String {
    glassdb_engine::ping().to_owned()
}
