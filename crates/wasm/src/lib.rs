//! Thin `wasm-bindgen` layer over the GlassDB engine.
//!
//! Every method of [`GlassDbWasm`] answers with a JSON string and throws the
//! error message. The logic lives in [`Session`], free of JavaScript types, so
//! that it is tested natively.

mod session;

use session::Session;
use wasm_bindgen::prelude::{wasm_bindgen, JsValue};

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

fn js(result: Result<String, String>) -> Result<String, JsValue> {
    result.map_err(|message| JsValue::from_str(&message))
}

/// An in-memory database.
///
/// The configuration is optional JSON such as
/// `{"max_keys_per_node": 3, "buffer_pool_capacity": 6}`; missing fields take
/// those values.
#[wasm_bindgen]
pub struct GlassDbWasm {
    session: Session,
}

#[wasm_bindgen]
impl GlassDbWasm {
    /// Creates an empty database.
    #[wasm_bindgen(constructor)]
    pub fn new(config_json: Option<String>) -> Result<GlassDbWasm, JsValue> {
        Session::new(config_json.as_deref())
            .map(|session| Self { session })
            .map_err(|message| JsValue::from_str(&message))
    }

    /// Runs one SQL statement: `columns`, `rows`, `message`, `rows_affected`,
    /// `events`, `state` and `diskState`.
    pub fn execute(&mut self, sql: &str) -> Result<String, JsValue> {
        js(self.session.execute(sql))
    }

    /// The whole state of the database.
    #[wasm_bindgen(js_name = inspectState)]
    pub fn inspect_state(&mut self) -> Result<String, JsValue> {
        js(self.session.inspect_state())
    }

    /// Loses everything in RAM: `events`, `state` and `diskState`.
    #[wasm_bindgen(js_name = simulateCrash)]
    pub fn simulate_crash(&mut self) -> Result<String, JsValue> {
        js(self.session.simulate_crash())
    }

    /// Replays the log: `report`, `events`, `state` and `diskState`.
    pub fn recover(&mut self) -> Result<String, JsValue> {
        js(self.session.recover())
    }

    /// The annotated bytes of a page, from `"ram"` or `"disk"`.
    #[wasm_bindgen(js_name = getPageHex)]
    pub fn get_page_hex(&mut self, page_id: u32, source: &str) -> Result<String, JsValue> {
        js(self.session.get_page_hex(page_id, source))
    }

    /// Replaces the database with an empty one, keeping the configuration when
    /// none is given: `state` and `diskState`.
    pub fn reset(&mut self, config_json: Option<String>) -> Result<String, JsValue> {
        js(self.session.reset(config_json.as_deref()))
    }
}
