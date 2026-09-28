//! The store: one Dolt database, `knowledge`, served by `dolt sql-server` for this process.
//!
//! Knowledge, the Truth, the work orders, and the raw agent sessions are tables of it. Each
//! write that ends a step is one Dolt commit, so every revision can be read back with
//! `dolt log` and `dolt diff`. The store holds one connection behind one lock.

use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Mutex;
use std::thread::sleep;
use std::time::{Duration, Instant};

use mysql::prelude::Queryable;
use mysql::{Conn, OptsBuilder, Params, Row, Value as Sql};

use crate::errors::{LoopEnd, Result};
use crate::values::{Component, Record, Statement, WorkOrder, now, sha256};

pub const DATABASE: &str = "knowledge";
const AUTHOR: &str = "telos-system-core <telos-system-core@localhost>";
const START_TIMEOUT: Duration = Duration::from_secs(30);

const SCHEMA: &[&str] = &[
    "CREATE TABLE information (
        record_id VARCHAR(32) PRIMARY KEY, seq INT NOT NULL, prompt_key VARCHAR(255) NOT NULL,
        pass INT NOT NULL, work_order_id VARCHAR(32) NULL, principal VARCHAR(32) NULL,
        channel VARCHAR(32) NULL, label VARCHAR(1024) NOT NULL, content LONGTEXT NOT NULL,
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
        revision INT PRIMARY KEY, prompt_key VARCHAR(255) NOT NULL, pass INT NOT NULL,
        applied INT NOT NULL, rejected INT NOT NULL, downgraded INT NOT NULL,
        created_at VARCHAR(40) NOT NULL)",
    "CREATE TABLE rejections (
        revision INT NOT NULL, n INT NOT NULL, operation JSON NOT NULL, reason TEXT NOT NULL,
        PRIMARY KEY (revision, n))",
    "CREATE TABLE work_orders (
        work_order_id VARCHAR(32) PRIMARY KEY, prompt_key VARCHAR(255) NOT NULL, pass INT NOT NULL,
        goal LONGTEXT NOT NULL, done_condition LONGTEXT NULL, action_class VARCHAR(32) NULL,
        confidence DOUBLE NULL, reason JSON NOT NULL, constraints_list JSON NOT NULL,
        directory VARCHAR(512) NOT NULL, brief LONGTEXT NULL, brief_tokens INT NULL,
        created_at VARCHAR(40) NOT NULL)",
    "CREATE TABLE session_events (
        work_order_id VARCHAR(32) NOT NULL, n INT NOT NULL, agent VARCHAR(32) NOT NULL,
        line LONGTEXT NOT NULL, captured_at VARCHAR(40) NOT NULL,
        PRIMARY KEY (work_order_id, n))",
];

fn dolt_error(message: impl Into<String>) -> LoopEnd {
    LoopEnd::failed("dolt_error", message)
}

/// One `dolt sql-server` for this process, and one connection to it.
pub struct Store {
    root: PathBuf,
    data_dir: PathBuf,
    server: Mutex<Child>,
    connection: Mutex<Conn>,
}

impl Store {
    pub fn open(root: &Path) -> Result<Store> {
        let data_dir = root.join("data");
        let dolt_root = root.join("dolt-root");
        fs::create_dir_all(&data_dir).map_err(|e| dolt_error(e.to_string()))?;
        fs::create_dir_all(&dolt_root).map_err(|e| dolt_error(e.to_string()))?;
        for (key, value) in [
            ("user.name", "telos-system-core"),
            ("user.email", "telos-system-core@localhost"),
        ] {
            let status = Command::new("dolt")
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
        let server = Command::new("dolt")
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
            data_dir,
            server: Mutex::new(server),
            connection: Mutex::new(connection),
        };
        store.execute(&format!("CREATE DATABASE IF NOT EXISTS {DATABASE}"), ())?;
        store.execute(&format!("USE {DATABASE}"), ())?;
        for statement in SCHEMA {
            store.execute(statement, ())?;
        }
        store.commit("The tables of Knowledge, Truth, work orders, and sessions")?;
        Ok(store)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn execute<P: Into<Params>>(&self, sql: &str, params: P) -> Result<()> {
        let mut connection = self.connection.lock().unwrap();
        connection
            .exec_drop(sql, params)
            .map_err(|e| dolt_error(format!("{e}: {}", head(sql))))
    }

    pub fn query<P: Into<Params>>(&self, sql: &str, params: P) -> Result<Vec<Row>> {
        let mut connection = self.connection.lock().unwrap();
        connection
            .exec(sql, params)
            .map_err(|e| dolt_error(format!("{e}: {}", head(sql))))
    }

    fn count(&self, sql: &str) -> Result<i64> {
        let rows = self.query(sql, ())?;
        Ok(rows
            .first()
            .and_then(|row| row.get::<i64, _>(0))
            .unwrap_or(0))
    }

    /// One Dolt commit of every change. It returns the commit hash.
    pub fn commit(&self, message: &str) -> Result<String> {
        let rows = self.query(
            "CALL DOLT_COMMIT('-A', '--allow-empty', '-m', ?, '--author', ?)",
            (message, AUTHOR),
        )?;
        Ok(rows
            .first()
            .and_then(|row| row.get::<String, _>(0))
            .unwrap_or_default())
    }

    pub fn commit_count(&self) -> Result<i64> {
        self.count("SELECT COUNT(*) FROM dolt_log")
    }

    /// Copy the database directory, with its whole history, to `destination`.
    pub fn copy_to(&self, destination: &Path) -> std::io::Result<()> {
        let _held = self.connection.lock().unwrap();
        if destination.exists() {
            fs::remove_dir_all(destination)?;
        }
        copy_dir(&self.data_dir.join(DATABASE), destination)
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

    pub fn knowledge_size(&self) -> Result<i64> {
        self.count("SELECT COUNT(*) FROM information")
    }

    pub fn add_records(&self, records: &[Record], prompt_key: &str, pass: i64) -> Result<()> {
        let start = self.knowledge_size()?;
        for (offset, r) in records.iter().enumerate() {
            let label: String = r.label.chars().take(1024).collect();
            self.execute(
                "INSERT INTO information VALUES (?,?,?,?,?,?,?,?,?,?,?)",
                Params::Positional(vec![
                    r.record_id.clone().into(),
                    (start + offset as i64).into(),
                    prompt_key.into(),
                    pass.into(),
                    r.work_order_id.clone().into(),
                    r.principal.clone().into(),
                    r.channel.clone().into(),
                    label.into(),
                    r.content.clone().into(),
                    sha256(&r.content).into(),
                    r.received_at.clone().into(),
                ]),
            )?;
        }
        Ok(())
    }

    pub fn add_components(&self, components: &[Component], pass: i64, form: &str) -> Result<()> {
        for c in components {
            self.execute(
                "INSERT INTO components VALUES (?,?,?,?,?,?,?,?)",
                Params::Positional(vec![
                    c.component_id.clone().into(),
                    c.record_id.clone().into(),
                    pass.into(),
                    c.kind.clone().into(),
                    c.text.clone().into(),
                    c.principal.clone().into(),
                    c.valid_until.clone().into(),
                    form.into(),
                ]),
            )?;
        }
        Ok(())
    }

    pub fn records(&self) -> Result<Vec<Record>> {
        let rows = self.query(
            "SELECT record_id, principal, channel, label, content, work_order_id, received_at \
             FROM information ORDER BY seq",
            (),
        )?;
        Ok(rows
            .into_iter()
            .map(|row| Record {
                record_id: text(&row, "record_id"),
                principal: optional(&row, "principal"),
                channel: optional(&row, "channel"),
                label: text(&row, "label"),
                content: text(&row, "content"),
                work_order_id: optional(&row, "work_order_id"),
                received_at: text(&row, "received_at"),
            })
            .collect())
    }

    pub fn components(&self, ids: &[String]) -> Result<Vec<Component>> {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        let marks = vec!["?"; ids.len()].join(",");
        let rows = self.query(
            &format!(
                "SELECT component_id, record_id, kind, text, principal, valid_until \
                 FROM components WHERE component_id IN ({marks})"
            ),
            Params::Positional(ids.iter().map(|i| Sql::from(i.as_str())).collect()),
        )?;
        Ok(rows
            .into_iter()
            .map(|row| Component {
                component_id: text(&row, "component_id"),
                record_id: text(&row, "record_id"),
                kind: text(&row, "kind"),
                text: text(&row, "text"),
                principal: optional(&row, "principal"),
                valid_until: optional(&row, "valid_until"),
            })
            .collect())
    }

    // The Truth.

    pub fn current_statements(&self) -> Result<Vec<Statement>> {
        let rows = self.query(
            "SELECT statement_id, version, kind, status, text, support, observed, revision, \
             valid_until, note FROM statements WHERE current = TRUE ORDER BY statement_id",
            (),
        )?;
        Ok(rows.into_iter().map(|row| statement(&row)).collect())
    }

    pub fn revision_count(&self) -> Result<i64> {
        self.count("SELECT COUNT(*) FROM revisions")
    }

    /// Close the versions that end, add the new ones, record the rejections, and commit.
    #[allow(clippy::too_many_arguments)]
    pub fn write_revision(
        &self,
        revision: i64,
        prompt_key: &str,
        pass: i64,
        new_versions: &[Statement],
        closed: &[(String, i64)],
        rejected: &[(serde_json::Value, String)],
        downgraded: i64,
    ) -> Result<String> {
        for (statement_id, version) in closed {
            self.execute(
                "UPDATE statements SET current = FALSE WHERE statement_id = ? AND version = ?",
                (statement_id.as_str(), *version),
            )?;
        }
        for s in new_versions {
            let current = s.status != "superseded" && s.status != "retired";
            self.execute(
                "INSERT INTO statements VALUES (?,?,?,?,?,?,?,?,?,?,?)",
                Params::Positional(vec![
                    s.statement_id.clone().into(),
                    s.version.into(),
                    s.revision.into(),
                    s.kind.clone().into(),
                    s.status.clone().into(),
                    s.text.clone().into(),
                    serde_json::to_string(&s.support).unwrap().into(),
                    s.observed.into(),
                    s.valid_until.clone().into(),
                    s.note.clone().into(),
                    current.into(),
                ]),
            )?;
        }
        for (n, (operation, reason)) in rejected.iter().enumerate() {
            self.execute(
                "INSERT INTO rejections VALUES (?,?,?,?)",
                (revision, n as i64, operation.to_string(), reason.as_str()),
            )?;
        }
        self.execute(
            "INSERT INTO revisions VALUES (?,?,?,?,?,?,?)",
            Params::Positional(vec![
                revision.into(),
                prompt_key.into(),
                pass.into(),
                (new_versions.len() as i64).into(),
                (rejected.len() as i64).into(),
                downgraded.into(),
                now().into(),
            ]),
        )?;
        self.commit(&format!("Truth revision {revision}"))
    }

    // Work orders and sessions.

    pub fn add_work_order(&self, order: &WorkOrder, prompt_key: &str, pass: i64) -> Result<()> {
        self.execute(
            "INSERT INTO work_orders VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)",
            Params::Positional(vec![
                order.work_order_id.clone().into(),
                prompt_key.into(),
                pass.into(),
                order.goal.clone().into(),
                order.done_condition.clone().into(),
                order.action_class.clone().into(),
                order.confidence.into(),
                serde_json::to_string(&order.reason).unwrap().into(),
                serde_json::to_string(&order.constraints).unwrap().into(),
                order.directory.clone().into(),
                Sql::NULL,
                Sql::NULL,
                now().into(),
            ]),
        )
    }

    pub fn set_brief(&self, work_order_id: &str, brief: &str, tokens: usize) -> Result<()> {
        self.execute(
            "UPDATE work_orders SET brief = ?, brief_tokens = ? WHERE work_order_id = ?",
            (brief, tokens as i64, work_order_id),
        )
    }

    pub fn add_session_event(
        &self,
        work_order_id: &str,
        n: i64,
        agent: &str,
        line: &str,
    ) -> Result<()> {
        self.execute(
            "INSERT INTO session_events VALUES (?,?,?,?,?)",
            (work_order_id, n, agent, line, now()),
        )
    }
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
    sql.chars().take(200).collect()
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// A text column. A JSON or text column may come back as bytes.
fn text(row: &Row, column: &str) -> String {
    optional(row, column).unwrap_or_default()
}

fn optional(row: &Row, column: &str) -> Option<String> {
    match row.get_opt::<Sql, _>(column)?.ok()? {
        Sql::NULL => None,
        Sql::Bytes(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
        other => Some(other.as_sql(true).trim_matches('\'').to_string()),
    }
}

fn integer(row: &Row, column: &str) -> i64 {
    match row.get_opt::<Sql, _>(column).and_then(|v| v.ok()) {
        Some(Sql::Int(n)) => n,
        Some(Sql::UInt(n)) => n as i64,
        Some(Sql::Bytes(bytes)) => String::from_utf8_lossy(&bytes).parse().unwrap_or(0),
        _ => 0,
    }
}

fn statement(row: &Row) -> Statement {
    Statement {
        statement_id: text(row, "statement_id"),
        version: integer(row, "version"),
        kind: text(row, "kind"),
        status: text(row, "status"),
        text: text(row, "text"),
        support: serde_json::from_str(&text(row, "support")).unwrap_or_default(),
        observed: integer(row, "observed") != 0,
        revision: integer(row, "revision"),
        valid_until: optional(row, "valid_until"),
        note: optional(row, "note"),
    }
}
