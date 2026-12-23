//! `<app data>/google/sync.db`: what NoteDeck knows about the Google account. It is kept out of
//! the libraries (which are shared through Git or cloud folders) and holds no token.
//!
//! Rows belong to an account (`sub`). Later phases add their tables in `migrate`, each with a
//! `sub` column, so that one account can never see another's.

use std::path::{Path, PathBuf};
use std::time::Duration;

use notedeck_types::google::GoogleParts;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};

use crate::history::{private_dir, restrict};

const VERSION: i64 = 5;
const FILE: &str = "sync.db";

#[derive(Debug, Clone, PartialEq)]
pub struct Account {
    pub sub: String,
    pub email: String,
    /// The `scope` value Google granted.
    pub scope: String,
    pub wanted: GoogleParts,
    /// The OAuth client the refresh token was issued to; only that one can use it.
    pub client_id: String,
    /// The refresh token is in the keyring (not just in memory).
    pub persisted: bool,
    pub reconnect: bool,
}

pub struct Store {
    pub(super) conn: Connection,
}

pub(super) fn err(e: rusqlite::Error) -> String {
    format!("Google data: {e}")
}

fn file(dir: &Path) -> PathBuf {
    dir.join(FILE)
}

impl Store {
    /// Open, creating it (private to this user) when there is none.
    pub fn create(dir: &Path) -> Result<Self, String> {
        private_dir(dir)?;
        // Made by us first, so it is never readable by others; SQLite gives its side files
        // the same permissions.
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(false);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(file(dir)).map_err(|e| format!("Google data: {e}"))?;
        restrict(&file(dir), 0o600)?;
        Self::open_file(&file(dir))
    }

    /// The file that exists once somebody connected.
    pub fn file_in(dir: &Path) -> std::path::PathBuf {
        file(dir)
    }

    /// `None` when nobody ever connected: nothing is created then.
    pub fn existing(dir: &Path) -> Result<Option<Self>, String> {
        if !file(dir).exists() {
            return Ok(None);
        }
        Self::open_file(&file(dir)).map(Some)
    }

    fn open_file(path: &Path) -> Result<Self, String> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(err)?;
        conn.busy_timeout(Duration::from_secs(5)).map_err(err)?;
        conn.pragma_update(None, "journal_mode", "WAL").map_err(err)?;
        let mut store = Store { conn };
        store.migrate()?;
        Ok(store)
    }

    fn version(conn: &Connection) -> Result<i64, String> {
        conn.query_row("PRAGMA user_version", [], |r| r.get(0)).map_err(err)
    }

    fn migrate(&mut self) -> Result<(), String> {
        let found = Self::version(&self.conn)?;
        if found == VERSION {
            return Ok(());
        }
        let tx = self.conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(err)?;
        let found = Self::version(&tx)?;
        if found > VERSION {
            return Err("The Google data was written by a newer NoteDeck. Update NoteDeck".into());
        }
        if found < 1 {
            tx.execute_batch(
                "CREATE TABLE account (
                     sub TEXT PRIMARY KEY, email TEXT NOT NULL, scope TEXT NOT NULL,
                     want_tasks INTEGER NOT NULL, want_calendar INTEGER NOT NULL,
                     client_id TEXT NOT NULL, persisted INTEGER NOT NULL,
                     reconnect INTEGER NOT NULL, current INTEGER NOT NULL);
                 CREATE TABLE kv (
                     sub TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL,
                     PRIMARY KEY (sub, key));",
            )
            .map_err(err)?;
        }
        if found < 2 {
            tx.execute_batch(super::sync_store::SCHEMA).map_err(err)?;
        }
        if found < 3 {
            tx.execute_batch(super::cal_store::SCHEMA).map_err(err)?;
        }
        if found < 4 {
            tx.execute_batch(super::cal_queue::SCHEMA).map_err(err)?;
        }
        if found < 5 {
            // Who organises an event. Until it is read again it is not known, and the event
            // is read-only.
            tx.execute_batch(
                "ALTER TABLE cal_events ADD COLUMN organizer_email TEXT NOT NULL DEFAULT '';
                 UPDATE cal_windows SET stale = 1;",
            )
            .map_err(err)?;
        }
        tx.pragma_update(None, "user_version", VERSION).map_err(err)?;
        tx.commit().map_err(err)
    }

    /// The signed-in account.
    pub fn account(&self) -> Result<Option<Account>, String> {
        self.conn
            .query_row(
                "SELECT sub, email, scope, want_tasks, want_calendar, client_id, persisted, reconnect FROM account WHERE current = 1",
                [],
                |r| {
                    Ok(Account {
                        sub: r.get(0)?,
                        email: r.get(1)?,
                        scope: r.get(2)?,
                        wanted: GoogleParts { tasks: r.get(3)?, calendar: r.get(4)? },
                        client_id: r.get(5)?,
                        persisted: r.get(6)?,
                        reconnect: r.get(7)?,
                    })
                },
            )
            .optional()
            .map_err(err)
    }

    /// Make `a` the signed-in account. Another account's rows stay under its own `sub`.
    pub fn set_account(&mut self, a: &Account) -> Result<(), String> {
        let tx = self.conn.transaction().map_err(err)?;
        tx.execute("UPDATE account SET current = 0", []).map_err(err)?;
        tx.execute(
            "INSERT OR REPLACE INTO account VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1)",
            params![a.sub, a.email, a.scope, a.wanted.tasks, a.wanted.calendar, a.client_id, a.persisted, a.reconnect],
        )
        .map_err(err)?;
        tx.commit().map_err(err)
    }

    pub fn value(&self, sub: &str, key: &str) -> Result<Option<String>, String> {
        self.conn
            .query_row("SELECT value FROM kv WHERE sub = ?1 AND key = ?2", params![sub, key], |r| r.get(0))
            .optional()
            .map_err(err)
    }

    pub fn set_value(&self, sub: &str, key: &str, value: Option<&str>) -> Result<(), String> {
        match value {
            Some(v) => self.conn.execute("INSERT OR REPLACE INTO kv VALUES (?1, ?2, ?3)", params![sub, key, v]),
            None => self.conn.execute("DELETE FROM kv WHERE sub = ?1 AND key = ?2", params![sub, key]),
        }
        .map(|_| ())
        .map_err(err)
    }

    /// No rows of another account than `sub` stay: every table that has accounts.
    pub fn purge_others(&mut self, sub: &str) -> Result<(), String> {
        let tx = self.conn.transaction().map_err(err)?;
        let tables: Vec<String> = {
            let mut stmt = tx
                .prepare("SELECT m.name FROM sqlite_master m JOIN pragma_table_info(m.name) c ON c.name = 'sub' WHERE m.type = 'table'")
                .map_err(err)?;
            let rows = stmt.query_map([], |r| r.get(0)).map_err(err)?;
            rows.collect::<rusqlite::Result<_>>().map_err(err)?
        };
        for table in tables {
            tx.execute(&format!("DELETE FROM {table} WHERE sub <> ?1"), [sub]).map_err(err)?;
        }
        tx.commit().map_err(err)
    }

    /// Remove everything. Open `Store`s must be dropped first.
    pub fn delete(dir: &Path) -> Result<(), String> {
        for name in [FILE, "sync.db-wal", "sync.db-shm", "sync.db-journal"] {
            match retry_busy(|| std::fs::remove_file(dir.join(name))) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("Could not delete the Google data: {e}")),
            }
        }
        Ok(())
    }
}

/// Windows refuses to delete a file that is open (a status check reading it at that moment):
/// try again for about a second.
fn retry_busy(mut work: impl FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    let mut left = 20;
    loop {
        let result = work();
        match &result {
            // 32 and 33 are Windows' sharing and lock violations.
            Err(e) if left > 0 && (e.kind() == std::io::ErrorKind::PermissionDenied || (cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33)))) => {
                left -= 1;
                std::thread::sleep(Duration::from_millis(50));
            }
            _ => return result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(sub: &str) -> Account {
        Account {
            sub: sub.into(),
            email: format!("{sub}@example.com"),
            scope: "openid".into(),
            wanted: GoogleParts { tasks: true, calendar: false },
            client_id: "c".into(),
            persisted: true,
            reconnect: false,
        }
    }

    #[test]
    fn rows_belong_to_their_account_and_newer_data_is_refused() {
        let tmp = tempdir("store");
        let dir = tmp.join("google");
        assert!(Store::existing(&dir).unwrap().is_none());
        assert!(!dir.exists());
        let mut store = Store::create(&dir).unwrap();
        store.set_account(&account("a")).unwrap();
        store.set_value("a", "cursor", Some("1")).unwrap();
        store.set_account(&account("b")).unwrap();
        assert_eq!(store.account().unwrap().unwrap().sub, "b");
        assert_eq!(store.value("b", "cursor").unwrap(), None);
        assert_eq!(store.value("a", "cursor").unwrap().as_deref(), Some("1"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!((mode(&dir), mode(&file(&dir))), (0o700, 0o600));
        }
        store.conn.pragma_update(None, "user_version", VERSION + 1).unwrap();
        drop(store);
        assert!(Store::existing(&dir).err().unwrap().contains("newer"));
        Store::delete(&dir).unwrap();
        assert!(Store::existing(&dir).unwrap().is_none());
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn a_version_1_database_is_migrated() {
        let dir = tempdir("v1");
        let conn = Connection::open(file(&dir)).unwrap();
        conn.execute_batch(
            "CREATE TABLE account (
                 sub TEXT PRIMARY KEY, email TEXT NOT NULL, scope TEXT NOT NULL,
                 want_tasks INTEGER NOT NULL, want_calendar INTEGER NOT NULL,
                 client_id TEXT NOT NULL, persisted INTEGER NOT NULL,
                 reconnect INTEGER NOT NULL, current INTEGER NOT NULL);
             CREATE TABLE kv (sub TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (sub, key));
             INSERT INTO account VALUES ('a', 'a@example.com', 'openid', 1, 0, 'c', 1, 0, 1);
             INSERT INTO kv VALUES ('a', 'k', 'v');
             PRAGMA user_version = 1;",
        )
        .unwrap();
        drop(conn);
        let store = Store::existing(&dir).unwrap().unwrap();
        assert_eq!(store.account().unwrap(), Some(account("a")));
        assert_eq!(store.value("a", "k").unwrap().as_deref(), Some("v"));
        assert!(store.links("a").unwrap().is_empty() && store.lists("a").unwrap().is_empty() && store.questions("a").unwrap().is_empty());
        assert_eq!(Store::version(&store.conn).unwrap(), VERSION);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_version_2_database_gets_the_calendar_tables_and_keeps_its_rows() {
        let dir = tempdir("v2");
        let conn = Connection::open(file(&dir)).unwrap();
        conn.execute_batch(
            "CREATE TABLE account (
                 sub TEXT PRIMARY KEY, email TEXT NOT NULL, scope TEXT NOT NULL,
                 want_tasks INTEGER NOT NULL, want_calendar INTEGER NOT NULL,
                 client_id TEXT NOT NULL, persisted INTEGER NOT NULL,
                 reconnect INTEGER NOT NULL, current INTEGER NOT NULL);
             CREATE TABLE kv (sub TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (sub, key));
             INSERT INTO account VALUES ('a', 'a@example.com', 'openid', 1, 0, 'c', 1, 0, 1);
             INSERT INTO kv VALUES ('a', 'k', 'v');",
        )
        .unwrap();
        conn.execute_batch(crate::google::sync_store::SCHEMA).unwrap();
        conn.execute("INSERT INTO lists (sub, id, title, shown, target, full_at, cursor) VALUES ('a', 'L1', 'Mine', 1, 1, 0, '')", []).unwrap();
        conn.pragma_update(None, "user_version", 2).unwrap();
        drop(conn);
        let store = Store::existing(&dir).unwrap().unwrap();
        assert_eq!(store.account().unwrap(), Some(account("a")));
        assert_eq!(store.value("a", "k").unwrap().as_deref(), Some("v"));
        assert_eq!(store.lists("a").unwrap().len(), 1);
        assert!(store.calendars("a").unwrap().is_empty() && store.extra_windows("a").unwrap().is_empty());
        assert_eq!(Store::version(&store.conn).unwrap(), VERSION);
        assert!(store.ops("a").unwrap().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_version_3_database_gets_the_queue_and_keeps_its_events() {
        let dir = tempdir("v3");
        drop(Store::create(&dir).unwrap());
        let conn = Connection::open(file(&dir)).unwrap();
        conn.execute_batch("DROP TABLE cal_queue; ALTER TABLE cal_events DROP COLUMN organizer_email; INSERT INTO cal_extra VALUES ('a', 'x', 'y', 1); PRAGMA user_version = 3;").unwrap();
        drop(conn);
        let store = Store::existing(&dir).unwrap().unwrap();
        assert_eq!(Store::version(&store.conn).unwrap(), VERSION);
        assert!(store.ops("a").unwrap().is_empty());
        assert_eq!(store.extra_windows("a").unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_version_4_database_gets_the_organizer_and_reads_its_events_again() {
        let dir = tempdir("v4");
        drop(Store::create(&dir).unwrap());
        let conn = Connection::open(file(&dir)).unwrap();
        conn.execute_batch(
            "ALTER TABLE cal_events DROP COLUMN organizer_email;
             INSERT INTO cal_windows VALUES ('a', 'c', 'x', 'y', 1, 0);
             PRAGMA user_version = 4;",
        )
        .unwrap();
        drop(conn);
        let store = Store::existing(&dir).unwrap().unwrap();
        assert_eq!(Store::version(&store.conn).unwrap(), VERSION);
        assert!(store.windows("a", "c").unwrap()[0].stale);
        assert!(store.events_around("a", (0, 1), ("x", "y")).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_delete_that_is_refused_for_a_moment_is_tried_again() {
        use std::io::{Error, ErrorKind};
        let mut calls = 0;
        retry_busy(|| {
            calls += 1;
            if calls < 3 { Err(Error::from(ErrorKind::PermissionDenied)) } else { Ok(()) }
        })
        .unwrap();
        assert_eq!(calls, 3);
        calls = 0;
        let refused = retry_busy(|| {
            calls += 1;
            Err(Error::from(ErrorKind::PermissionDenied))
        });
        assert!(refused.is_err() && calls == 21);
        calls = 0;
        assert!(retry_busy(|| { calls += 1; Err(Error::from(ErrorKind::NotFound)) }).is_err() && calls == 1);
    }

    fn tempdir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("notedeck-google-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
