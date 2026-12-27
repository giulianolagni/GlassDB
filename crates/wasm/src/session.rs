//! The database behind [`crate::GlassDbWasm`], speaking JSON.

use glassdb_engine::{
    Database, DbConfig, DbStateSnapshot, DiskSnapshot, GlassError, MemoryBackend, MemoryWalBackend,
    PageSource, RecoveryReport, SqlValue, TraceEvent,
};
use serde::{Deserialize, Serialize};

/// Small enough for splits and evictions to show up in the interface.
const DEFAULT_MAX_KEYS: u32 = 3;
const DEFAULT_POOL_CAPACITY: usize = 6;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigInput {
    max_keys_per_node: Option<u32>,
    buffer_pool_capacity: Option<usize>,
}

fn parse_config(json: Option<&str>) -> Result<DbConfig, String> {
    let input: ConfigInput = match json {
        Some(json) => {
            serde_json::from_str(json).map_err(|error| format!("invalid configuration: {error}"))?
        }
        None => ConfigInput::default(),
    };
    Ok(DbConfig {
        max_keys_per_node: input.max_keys_per_node.unwrap_or(DEFAULT_MAX_KEYS),
        buffer_pool_capacity: input.buffer_pool_capacity.unwrap_or(DEFAULT_POOL_CAPACITY),
    })
}

#[derive(Serialize)]
struct State {
    state: DbStateSnapshot,
    /// `state.disk` again, for the convenience of the interface.
    #[serde(rename = "diskState")]
    disk_state: DiskSnapshot,
}

#[derive(Serialize)]
struct Executed {
    columns: Vec<String>,
    rows: Vec<Vec<SqlValue>>,
    message: String,
    rows_affected: usize,
    events: Vec<TraceEvent>,
    #[serde(flatten)]
    state: State,
}

#[derive(Serialize)]
struct Crashed {
    events: Vec<TraceEvent>,
    #[serde(flatten)]
    state: State,
}

#[derive(Serialize)]
struct Recovered {
    report: RecoveryReport,
    events: Vec<TraceEvent>,
    #[serde(flatten)]
    state: State,
}

type Db = Database<MemoryBackend, MemoryWalBackend>;

fn message(error: GlassError) -> String {
    error.to_string()
}

fn to_json(value: &impl Serialize) -> Result<String, String> {
    serde_json::to_string(value).map_err(|error| format!("serialization failed: {error}"))
}

fn open(config: DbConfig) -> Result<Db, String> {
    Database::open(MemoryBackend::new(), MemoryWalBackend::new(), config).map_err(message)
}

pub struct Session {
    db: Db,
    config: DbConfig,
}

impl Session {
    pub fn new(config_json: Option<&str>) -> Result<Self, String> {
        let config = parse_config(config_json)?;
        Ok(Self {
            db: open(config)?,
            config,
        })
    }

    fn state(&mut self) -> Result<State, String> {
        let state = self.db.inspect_state().map_err(message)?;
        Ok(State {
            disk_state: state.disk.clone(),
            state,
        })
    }

    pub fn execute(&mut self, sql: &str) -> Result<String, String> {
        let result = self.db.execute(sql).map_err(message)?;
        to_json(&Executed {
            columns: result.columns,
            rows: result.rows,
            message: result.message,
            rows_affected: result.rows_affected,
            events: result.events,
            state: self.state()?,
        })
    }

    pub fn inspect_state(&mut self) -> Result<String, String> {
        self.db
            .inspect_state()
            .and_then(|state| state.to_json())
            .map_err(message)
    }

    pub fn simulate_crash(&mut self) -> Result<String, String> {
        let events = self.db.simulate_crash().map_err(message)?;
        to_json(&Crashed {
            events,
            state: self.state()?,
        })
    }

    pub fn recover(&mut self) -> Result<String, String> {
        let (report, events) = self.db.recover().map_err(message)?;
        to_json(&Recovered {
            report,
            events,
            state: self.state()?,
        })
    }

    pub fn get_page_hex(&mut self, page_id: u32, source: &str) -> Result<String, String> {
        let source = if source.eq_ignore_ascii_case("ram") {
            PageSource::Ram
        } else if source.eq_ignore_ascii_case("disk") {
            PageSource::Disk
        } else {
            return Err(format!(
                "unknown page source '{source}': use \"ram\" or \"disk\""
            ));
        };
        self.db
            .inspect_page_hex(page_id, source)
            .and_then(|page| page.to_json())
            .map_err(message)
    }

    pub fn reset(&mut self, config_json: Option<&str>) -> Result<String, String> {
        let config = match config_json {
            Some(json) => parse_config(Some(json))?,
            None => self.config,
        };
        // The current database survives a rejected configuration.
        self.db = open(config)?;
        self.config = config;
        to_json(&self.state()?)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;

    fn value(result: Result<String, String>) -> Value {
        serde_json::from_str(&result.unwrap()).unwrap()
    }

    fn table(rows: i64) -> Session {
        let mut session = Session::new(None).unwrap();
        session
            .execute("CREATE TABLE t (id INT PRIMARY KEY, v TEXT)")
            .unwrap();
        for id in 1..=rows {
            session
                .execute(&format!("INSERT INTO t VALUES ({id}, 'v{id}')"))
                .unwrap();
        }
        session
    }

    #[test]
    fn configuration_defaults_and_overrides() {
        let mut session = Session::new(None).unwrap();
        let state = value(session.inspect_state());
        assert_eq!(state["header"]["max_keys_per_node"], 3);
        assert_eq!(state["buffer_pool"]["capacity"], 6);

        let mut session = Session::new(Some(r#"{"buffer_pool_capacity": 2}"#)).unwrap();
        let state = value(session.inspect_state());
        assert_eq!(state["header"]["max_keys_per_node"], 3);
        assert_eq!(state["buffer_pool"]["capacity"], 2);

        for bad in [
            "nope",
            r#"{"max_keys_per_node": 1}"#,
            r#"{"buffer_pool_capacity": 0}"#,
            r#"{"maxKeys": 4}"#,
        ] {
            assert!(Session::new(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn execute_answers_with_result_events_and_state() {
        let mut session = table(4);
        let response = value(session.execute("SELECT * FROM t WHERE id = 2"));
        assert_eq!(response["columns"], json!(["id", "v"]));
        assert_eq!(response["rows"], json!([[2, "v2"]]));
        assert_eq!(response["rows_affected"], 0);
        assert!(response["message"].is_string());
        assert_eq!(response["events"][0]["type"], "QueryParsed");
        assert_eq!(response["state"]["tree"]["depth"], 2);
        assert_eq!(response["diskState"], response["state"]["disk"]);

        let inserted = value(session.execute("INSERT INTO t VALUES (5, 'e')"));
        assert_eq!(inserted["rows_affected"], 1);
        assert!(session.execute("SELECT * FROM missing").is_err());
    }

    #[test]
    fn crash_and_recover_keep_committed_rows() {
        let mut session = table(5);
        assert!(session.recover().is_err());
        let crashed = value(session.simulate_crash());
        assert_eq!(crashed["events"][0]["type"], "CrashSimulated");
        assert_eq!(crashed["state"]["crashed"], true);
        assert!(crashed["diskState"]["pages"].is_array());
        assert!(session.execute("SELECT * FROM t").is_err());

        let recovered = value(session.recover());
        assert!(recovered["report"]["replayed_pages"].as_u64() > Some(0));
        assert_eq!(recovered["events"][0]["type"], "RecoveryStart");
        assert_eq!(recovered["state"]["crashed"], false);
        assert_eq!(recovered["diskState"], recovered["state"]["disk"]);
        let rows = value(session.execute("SELECT * FROM t"));
        assert_eq!(rows["rows"].as_array().map(Vec::len), Some(5));
    }

    #[test]
    fn page_hex_accepts_either_source_in_any_case() {
        let mut session = table(1);
        for (source, name) in [("ram", "ram"), ("DISK", "disk")] {
            let page = value(session.get_page_hex(0, source));
            assert_eq!(page["source"], name);
            assert_eq!(page["bytes"].as_array().map(Vec::len), Some(4096));
            assert!(page["regions"].is_array());
        }
        assert!(session.get_page_hex(0, "tape").is_err());
    }

    #[test]
    fn reset_empties_the_database() {
        let mut session = table(3);
        assert!(session.reset(Some("{")).is_err());
        assert!(!value(session.inspect_state())["schema"].is_null());

        let reset = value(session.reset(Some(r#"{"max_keys_per_node": 4}"#)));
        assert!(reset["state"]["schema"].is_null());
        assert_eq!(reset["state"]["header"]["max_keys_per_node"], 4);
        assert_eq!(reset["diskState"], reset["state"]["disk"]);
        let kept = value(session.reset(None));
        assert_eq!(kept["state"]["header"]["max_keys_per_node"], 4);
    }
}
