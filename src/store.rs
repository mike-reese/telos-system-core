//! The store: one Dolt database, `knowledge`, served by `dolt sql-server` for this process. It
//! lives under the system's data directory, the system's own memory.
//!
//! Knowledge, the Truth, the work orders, the raw agent sessions, and the agent's tool calls are
//! tables of it. Each write that ends a step is one Dolt commit, so every revision can be read
//! back with `dolt log` and `dolt diff`. The store holds one connection behind one lock.
//!
//! Every read and every write of a row names the station that made it, and the store prints it
//! after the statement succeeds: a `store_read` with the ids of the rows it returned, or a
//! `store_write` with each row whole. The station is the caller's, given with each call, so two
//! threads that use the store at once never mix their events. A Dolt commit is not a row and
//! prints nothing.

use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};

use mysql::consts::ColumnType;
use mysql::prelude::Queryable;
use mysql::{Conn, OptsBuilder, Params, Row, Value as Sql};
use serde_json::{Map, Value, json};

use crate::errors::{LoopEnd, Result};
use crate::events::{Event, StoreRead, StoreWrite};
use crate::process::command;
use crate::telemetry::Recorder;
use crate::values::{Component, Record, Statement, WorkOrder, now, sha256};

pub const DATABASE: &str = "knowledge";
const AUTHOR: &str = "telos-system-core <telos-system-core@localhost>";
const START_TIMEOUT: Duration = Duration::from_secs(30);

/// The station of a call the loop makes outside any step.
pub const LOOP: &str = "loop";
/// The station of a call the agent makes with a tool.
pub const AGENT: &str = "agent";

const SCHEMA: &[&str] = &[
    "CREATE TABLE information (
        record_id VARCHAR(32) PRIMARY KEY, seq INT NOT NULL, prompt_id VARCHAR(255) NOT NULL,
        pass INT NOT NULL, work_order_id VARCHAR(32) NULL, principal VARCHAR(32) NULL,
        channel VARCHAR(32) NULL, label LONGTEXT NOT NULL, content LONGTEXT NOT NULL,
        content_sha256 CHAR(64) NOT NULL, received_at VARCHAR(40) NOT NULL)",
    "CREATE TABLE components (
        component_id VARCHAR(32) PRIMARY KEY, record_id VARCHAR(32) NOT NULL, pass INT NOT NULL,
        kind VARCHAR(32) NOT NULL, text LONGTEXT NOT NULL, principal VARCHAR(32) NULL,
        valid_until VARCHAR(40) NULL, form VARCHAR(64) NOT NULL)",
    "CREATE TABLE statements (
        statement_id VARCHAR(32) NOT NULL, version INT NOT NULL, revision INT NOT NULL,
        kind VARCHAR(32) NOT NULL, status VARCHAR(32) NOT NULL, text LONGTEXT NOT NULL,
        support JSON NOT NULL, observed BOOL NOT NULL, valid_until VARCHAR(40) NULL,
        note TEXT NULL, current BOOL NOT NULL, PRIMARY KEY (statement_id, version))",
    "CREATE TABLE revisions (
        revision INT PRIMARY KEY, prompt_id VARCHAR(255) NOT NULL, pass INT NOT NULL,
        applied INT NOT NULL, rejected INT NOT NULL, downgraded INT NOT NULL,
        created_at VARCHAR(40) NOT NULL)",
    "CREATE TABLE rejections (
        revision INT NOT NULL, n INT NOT NULL, operation JSON NOT NULL, reason TEXT NOT NULL,
        PRIMARY KEY (revision, n))",
    "CREATE TABLE work_orders (
        work_order_id VARCHAR(32) PRIMARY KEY, prompt_id VARCHAR(255) NOT NULL, pass INT NOT NULL,
        goal LONGTEXT NOT NULL, done_condition LONGTEXT NULL, action_class VARCHAR(32) NULL,
        confidence DOUBLE NULL, reason JSON NOT NULL, constraints_list JSON NOT NULL,
        brief_dir VARCHAR(512) NOT NULL, brief LONGTEXT NULL, brief_tokens INT NULL,
        created_at VARCHAR(40) NOT NULL)",
    "CREATE TABLE session_events (
        work_order_id VARCHAR(32) NOT NULL, n INT NOT NULL, agent VARCHAR(32) NOT NULL,
        line LONGTEXT NOT NULL, captured_at VARCHAR(40) NOT NULL,
        PRIMARY KEY (work_order_id, n))",
    "CREATE TABLE tool_calls (
        tool_call_id VARCHAR(32) PRIMARY KEY, work_order_id VARCHAR(32) NOT NULL,
        session_id VARCHAR(255) NULL, tool VARCHAR(64) NOT NULL, arguments JSON NOT NULL,
        result LONGTEXT NULL, error TEXT NULL, started_at VARCHAR(40) NOT NULL,
        duration_ms DOUBLE NOT NULL)",
];

fn dolt_error(message: impl Into<String>) -> LoopEnd {
    LoopEnd::failed("dolt_error", message)
}

/// Who makes a store call: one of the twelve steps, `agent` for a tool call of the agent, or
/// `loop` for a call the loop makes outside any step. Every store event names it.
#[derive(Debug, Clone, PartialEq)]
pub struct Station {
    pub name: String,
    pub prompt_id: String,
    pub pass: i64,
    pub work_order_id: Option<String>,
    pub tool_call_id: Option<String>,
}

impl Station {
    pub fn new(name: &str, prompt_id: &str, pass: i64, work_order_id: Option<String>) -> Self {
        Station {
            name: name.to_string(),
            prompt_id: prompt_id.to_string(),
            pass,
            work_order_id,
            tool_call_id: None,
        }
    }
}

/// One store row as JSON, by column. A JSON column is its value, a boolean column is a boolean,
/// and a number column is a number.
fn row_json(row: &Row) -> Value {
    let mut object = Map::new();
    for (index, column) in row.columns_ref().iter().enumerate() {
        let kind = column.column_type();
        let value = match row.as_ref(index) {
            None | Some(Sql::NULL) => Value::Null,
            Some(Sql::Int(n)) if kind == ColumnType::MYSQL_TYPE_TINY => Value::Bool(*n != 0),
            Some(Sql::Int(n)) => json!(n),
            Some(Sql::UInt(n)) => json!(n),
            Some(Sql::Float(n)) => json!(n),
            Some(Sql::Double(n)) => json!(n),
            Some(Sql::Bytes(bytes)) => {
                let text = String::from_utf8_lossy(bytes).into_owned();
                match kind {
                    ColumnType::MYSQL_TYPE_JSON => {
                        serde_json::from_str(&text).unwrap_or(Value::String(text))
                    }
                    ColumnType::MYSQL_TYPE_TINY => Value::Bool(text == "1"),
                    ColumnType::MYSQL_TYPE_LONG
                    | ColumnType::MYSQL_TYPE_LONGLONG
                    | ColumnType::MYSQL_TYPE_SHORT
                    | ColumnType::MYSQL_TYPE_INT24 => text
                        .parse::<i64>()
                        .map(Value::from)
                        .unwrap_or(Value::String(text)),
                    ColumnType::MYSQL_TYPE_DOUBLE
                    | ColumnType::MYSQL_TYPE_FLOAT
                    | ColumnType::MYSQL_TYPE_NEWDECIMAL => text
                        .parse::<f64>()
                        .map(Value::from)
                        .unwrap_or(Value::String(text)),
                    _ => Value::String(text),
                }
            }
            Some(other) => Value::String(other.as_sql(true).trim_matches('\'').to_string()),
        };
        object.insert(column.name_str().into_owned(), value);
    }
    Value::Object(object)
}

/// A JSON value as a statement parameter. An array or an object is a JSON column's text.
fn param(value: &Value) -> Sql {
    match value {
        Value::Null => Sql::NULL,
        Value::Bool(b) => Sql::Int(i64::from(*b)),
        Value::Number(n) => match n.as_i64() {
            Some(i) => Sql::Int(i),
            None => Sql::Double(n.as_f64().unwrap_or_default()),
        },
        Value::String(s) => Sql::from(s.as_str()),
        other => Sql::from(other.to_string()),
    }
}

fn columns(row: &Value) -> &Map<String, Value> {
    row.as_object().expect("a row is a JSON object")
}

fn key_text(row: &Value, key: &str) -> String {
    match &row[key] {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// One `dolt sql-server` for this process, one connection to it, and the recorder that prints
/// each read and write.
pub struct Store {
    root: PathBuf,
    server: Mutex<Child>,
    connection: Mutex<Conn>,
    recorder: Arc<Recorder>,
}

impl Store {
    pub fn open(root: &Path, recorder: Arc<Recorder>) -> Result<Store> {
        let data_dir = root.join("data");
        let dolt_root = root.join("dolt-root");
        fs::create_dir_all(&data_dir).map_err(|e| dolt_error(e.to_string()))?;
        fs::create_dir_all(&dolt_root).map_err(|e| dolt_error(e.to_string()))?;
        for (key, value) in [
            ("user.name", "telos-system-core"),
            ("user.email", "telos-system-core@localhost"),
        ] {
            let status = command("dolt")
                .args(["config", "--global", "--add", key, value])
                .env("DOLT_ROOT_PATH", &dolt_root)
                .current_dir(root)
                .output()
                .map_err(|e| dolt_error(format!("dolt config: {e}")))?;
            if !status.status.success() {
                return Err(dolt_error(
                    String::from_utf8_lossy(&status.stderr).to_string(),
                ));
            }
        }
        let port = free_port().map_err(|e| dolt_error(e.to_string()))?;
        let log =
            fs::File::create(root.join("sql-server.log")).map_err(|e| dolt_error(e.to_string()))?;
        let server = command("dolt")
            .args([
                "sql-server",
                "--host",
                "127.0.0.1",
                "--port",
                &port.to_string(),
            ])
            .arg("--data-dir")
            .arg(&data_dir)
            .args(["--loglevel", "warning"])
            .env("DOLT_ROOT_PATH", &dolt_root)
            .current_dir(&data_dir)
            .stdout(log.try_clone().map_err(|e| dolt_error(e.to_string()))?)
            .stderr(log)
            .spawn()
            .map_err(|e| dolt_error(format!("dolt sql-server: {e}")))?;
        let mut server = server;
        let connection = connect(&mut server, port)?;
        let store = Store {
            root: root.to_path_buf(),
            server: Mutex::new(server),
            connection: Mutex::new(connection),
            recorder,
        };
        store.execute(&format!("CREATE DATABASE IF NOT EXISTS {DATABASE}"), ())?;
        store.execute(&format!("USE {DATABASE}"), ())?;
        for statement in SCHEMA {
            store.execute(statement, ())?;
        }
        store.commit("The tables of Knowledge, Truth, work orders, sessions, and tool calls")?;
        Ok(store)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// A statement that touches no row: a table, a database, a commit.
    fn execute<P: Into<Params>>(&self, sql: &str, params: P) -> Result<()> {
        let mut connection = self.connection.lock().unwrap();
        connection
            .exec_drop(sql, params)
            .map_err(|e| dolt_error(format!("{e}: {}", head(sql))))
    }

    fn rows<P: Into<Params>>(&self, sql: &str, params: P) -> Result<Vec<Row>> {
        let mut connection = self.connection.lock().unwrap();
        connection
            .exec(sql, params)
            .map_err(|e| dolt_error(format!("{e}: {}", head(sql))))
    }

    fn read_event(&self, at: &Station, table: &str, ids: Vec<String>) {
        self.recorder.emit(Event::StoreRead(StoreRead {
            prompt_id: at.prompt_id.clone(),
            pass: at.pass,
            station: at.name.clone(),
            work_order_id: at.work_order_id.clone(),
            tool_call_id: at.tool_call_id.clone(),
            table: table.to_string(),
            ids,
        }));
    }

    fn write_event(&self, at: &Station, table: &str, operation: &str, rows: Vec<Value>) {
        self.recorder.emit(Event::StoreWrite(StoreWrite {
            prompt_id: at.prompt_id.clone(),
            pass: at.pass,
            station: at.name.clone(),
            work_order_id: at.work_order_id.clone(),
            tool_call_id: at.tool_call_id.clone(),
            table: table.to_string(),
            operation: operation.to_string(),
            rows,
        }));
    }

    /// Read rows of one table, each as JSON. The event names the value of `key` in each row.
    pub fn select<P: Into<Params>>(
        &self,
        at: &Station,
        table: &str,
        key: &str,
        sql: &str,
        params: P,
    ) -> Result<Vec<Value>> {
        let rows: Vec<Value> = self.rows(sql, params)?.iter().map(row_json).collect();
        self.read_event(at, table, rows.iter().map(|r| key_text(r, key)).collect());
        Ok(rows)
    }

    /// Count rows of one table. The event names no row.
    pub fn count(&self, at: &Station, table: &str, sql: &str) -> Result<i64> {
        let rows = self.rows(sql, ())?;
        let n = rows
            .first()
            .and_then(|row| row.get::<i64, _>(0))
            .unwrap_or(0);
        self.read_event(at, table, vec![]);
        Ok(n)
    }

    /// Insert rows, each a JSON object of its columns. The event holds each row as written.
    pub fn insert(&self, at: &Station, table: &str, rows: Vec<Value>) -> Result<()> {
        let mut written = vec![];
        for row in rows {
            let names: Vec<&String> = columns(&row).keys().collect();
            let sql = format!(
                "INSERT INTO {table} ({}) VALUES ({})",
                names
                    .iter()
                    .map(|n| n.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                vec!["?"; names.len()].join(", ")
            );
            let params = Params::Positional(columns(&row).values().map(param).collect());
            if let Err(error) = self.execute(&sql, params) {
                if !written.is_empty() {
                    self.write_event(at, table, "insert", written);
                }
                return Err(error);
            }
            written.push(row);
        }
        if !written.is_empty() {
            self.write_event(at, table, "insert", written);
        }
        Ok(())
    }

    /// Set columns of the rows a key names. The event holds each row whole, as it stands after
    /// the write, read back by its key.
    pub fn update(&self, at: &Station, table: &str, set: Value, key: Value) -> Result<()> {
        let set = columns(&set);
        let key = columns(&key);
        let assignments: Vec<String> = set.keys().map(|n| format!("{n} = ?")).collect();
        let conditions: Vec<String> = key.keys().map(|n| format!("{n} = ?")).collect();
        let mut params: Vec<Sql> = set.values().map(param).collect();
        params.extend(key.values().map(param));
        self.execute(
            &format!(
                "UPDATE {table} SET {} WHERE {}",
                assignments.join(", "),
                conditions.join(" AND ")
            ),
            Params::Positional(params),
        )?;
        let rows: Vec<Value> = self
            .rows(
                &format!("SELECT * FROM {table} WHERE {}", conditions.join(" AND ")),
                Params::Positional(key.values().map(param).collect()),
            )?
            .iter()
            .map(row_json)
            .collect();
        self.write_event(at, table, "update", rows);
        Ok(())
    }

    /// One Dolt commit of every change. It returns the commit hash.
    pub fn commit(&self, message: &str) -> Result<String> {
        let rows = self.rows(
            "CALL DOLT_COMMIT('-A', '--allow-empty', '-m', ?, '--author', ?)",
            (message, AUTHOR),
        )?;
        Ok(rows
            .first()
            .and_then(|row| row.get::<String, _>(0))
            .unwrap_or_default())
    }

    pub fn close(&self) {
        let mut server = self.server.lock().unwrap();
        if matches!(server.try_wait(), Ok(None)) {
            // SIGTERM lets the server end cleanly; a kill follows if it does not.
            unsafe {
                libc::kill(server.id() as i32, libc::SIGTERM);
            }
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                if !matches!(server.try_wait(), Ok(None)) {
                    return;
                }
                sleep(Duration::from_millis(50));
            }
            let _ = server.kill();
            let _ = server.wait();
        }
    }

    // Knowledge.

    pub fn knowledge_size(&self, at: &Station) -> Result<i64> {
        self.count(at, "information", "SELECT COUNT(*) FROM information")
    }

    /// Append records to Knowledge, in the prompt and the pass of the station.
    pub fn add_records(&self, records: &[Record], at: &Station) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let start = self.knowledge_size(at)?;
        let rows = records
            .iter()
            .enumerate()
            .map(|(offset, r)| {
                json!({
                    "record_id": r.record_id,
                    "seq": start + offset as i64,
                    "prompt_id": at.prompt_id,
                    "pass": at.pass,
                    "work_order_id": r.work_order_id,
                    "principal": r.principal,
                    "channel": r.channel,
                    "label": r.label,
                    "content": r.content,
                    "content_sha256": sha256(&r.content),
                    "received_at": r.received_at,
                })
            })
            .collect();
        self.insert(at, "information", rows)
    }

    pub fn add_components(&self, components: &[Component], form: &str, at: &Station) -> Result<()> {
        let rows = components
            .iter()
            .map(|c| {
                json!({
                    "component_id": c.component_id,
                    "record_id": c.record_id,
                    "pass": at.pass,
                    "kind": c.kind,
                    "text": c.text,
                    "principal": c.principal,
                    "valid_until": c.valid_until,
                    "form": form,
                })
            })
            .collect();
        self.insert(at, "components", rows)
    }

    pub fn records(&self, at: &Station) -> Result<Vec<Record>> {
        let rows = self.select(
            at,
            "information",
            "record_id",
            "SELECT record_id, principal, channel, label, content, work_order_id, received_at \
             FROM information ORDER BY seq",
            (),
        )?;
        Ok(rows.into_iter().map(typed).collect())
    }

    pub fn components(&self, ids: &[String], at: &Station) -> Result<Vec<Component>> {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        let marks = vec!["?"; ids.len()].join(",");
        let rows = self.select(
            at,
            "components",
            "component_id",
            &format!(
                "SELECT component_id, record_id, kind, text, principal, valid_until \
                 FROM components WHERE component_id IN ({marks})"
            ),
            Params::Positional(ids.iter().map(|i| Sql::from(i.as_str())).collect()),
        )?;
        Ok(rows.into_iter().map(typed).collect())
    }

    // The Truth.

    pub fn current_statements(&self, at: &Station) -> Result<Vec<Statement>> {
        let rows = self.select(
            at,
            "statements",
            "statement_id",
            "SELECT statement_id, version, kind, status, text, support, observed, revision, \
             valid_until, note FROM statements WHERE current = TRUE ORDER BY statement_id",
            (),
        )?;
        Ok(rows.into_iter().map(typed).collect())
    }

    pub fn revision_count(&self, at: &Station) -> Result<i64> {
        self.count(at, "revisions", "SELECT COUNT(*) FROM revisions")
    }

    /// Close the versions that end, add the new ones, record the rejections, and commit.
    pub fn write_revision(
        &self,
        revision: i64,
        new_versions: &[Statement],
        closed: &[(String, i64)],
        rejected: &[(Value, String)],
        downgraded: i64,
        at: &Station,
    ) -> Result<String> {
        for (statement_id, version) in closed {
            self.update(
                at,
                "statements",
                json!({"current": false}),
                json!({"statement_id": statement_id, "version": version}),
            )?;
        }
        let versions = new_versions
            .iter()
            .map(|s| {
                json!({
                    "statement_id": s.statement_id,
                    "version": s.version,
                    "revision": s.revision,
                    "kind": s.kind,
                    "status": s.status,
                    "text": s.text,
                    "support": s.support,
                    "observed": s.observed,
                    "valid_until": s.valid_until,
                    "note": s.note,
                    "current": s.status != "superseded" && s.status != "retired",
                })
            })
            .collect();
        self.insert(at, "statements", versions)?;
        let rejections = rejected
            .iter()
            .enumerate()
            .map(|(n, (operation, reason))| {
                json!({"revision": revision, "n": n, "operation": operation, "reason": reason})
            })
            .collect();
        self.insert(at, "rejections", rejections)?;
        self.insert(
            at,
            "revisions",
            vec![json!({
                "revision": revision,
                "prompt_id": at.prompt_id,
                "pass": at.pass,
                "applied": new_versions.len(),
                "rejected": rejected.len(),
                "downgraded": downgraded,
                "created_at": now(),
            })],
        )?;
        self.commit(&format!("Truth revision {revision}"))
    }

    // Work orders, sessions, and tool calls.

    pub fn add_work_order(&self, order: &WorkOrder, at: &Station) -> Result<()> {
        self.insert(
            at,
            "work_orders",
            vec![json!({
                "work_order_id": order.work_order_id,
                "prompt_id": at.prompt_id,
                "pass": at.pass,
                "goal": order.goal,
                "done_condition": order.done_condition,
                "action_class": order.action_class,
                "confidence": order.confidence,
                "reason": order.reason,
                "constraints_list": order.constraints,
                "brief_dir": order.brief_dir,
                "brief": null,
                "brief_tokens": null,
                "created_at": now(),
            })],
        )
    }

    pub fn set_brief(
        &self,
        work_order_id: &str,
        brief: &str,
        tokens: usize,
        at: &Station,
    ) -> Result<()> {
        self.update(
            at,
            "work_orders",
            json!({"brief": brief, "brief_tokens": tokens}),
            json!({"work_order_id": work_order_id}),
        )
    }

    pub fn add_session_event(
        &self,
        work_order_id: &str,
        n: i64,
        agent: &str,
        line: &str,
        at: &Station,
    ) -> Result<()> {
        self.insert(
            at,
            "session_events",
            vec![json!({
                "work_order_id": work_order_id,
                "n": n,
                "agent": agent,
                "line": line,
                "captured_at": now(),
            })],
        )
    }
}

/// A row read as JSON, as the value of the type that holds it.
fn typed<T: serde::de::DeserializeOwned>(row: Value) -> T {
    serde_json::from_value(row).expect("a row of the store has the fields of its value")
}

impl Drop for Store {
    fn drop(&mut self) {
        self.close();
    }
}

fn connect(server: &mut Child, port: u16) -> Result<Conn> {
    let deadline = Instant::now() + START_TIMEOUT;
    let mut last = String::new();
    while Instant::now() < deadline {
        if let Ok(Some(status)) = server.try_wait() {
            return Err(dolt_error(format!("dolt sql-server exited {status}")));
        }
        let options = OptsBuilder::new()
            .ip_or_hostname(Some("127.0.0.1"))
            .tcp_port(port)
            .user(Some("root"))
            .pass(None::<String>)
            .prefer_socket(false);
        match Conn::new(options) {
            Ok(connection) => return Ok(connection),
            Err(error) => last = error.to_string(),
        }
        sleep(Duration::from_millis(100));
    }
    Err(dolt_error(format!(
        "dolt sql-server did not accept a connection: {last}"
    )))
}

fn free_port() -> std::io::Result<u16> {
    Ok(TcpListener::bind("127.0.0.1:0")?.local_addr()?.port())
}

fn head(sql: &str) -> String {
    sql.to_string()
}
