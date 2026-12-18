// SPDX-License-Identifier: AGPL-3.0-only
//! What the server runs statements on. The community edition is one database; another edition can
//! provide its own [`Host`] (ADR-0026).

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use super::{BinaryIo, DbError, Engine, Outcome, Params, Session};
use crate::fql::{FqlError, Role, Statement};

/// Name of the database held by the data directory itself.
pub const DEFAULT_DATABASE: &str = "default";

/// The databases and accounts behind one server.
pub trait Host: Send + Sync {
    /// Runs one statement with a cooperative cancel flag.
    fn execute(
        &self,
        stmt: &Statement,
        session: &mut Session,
        params: &Params,
        io: Option<&mut dyn BinaryIo>,
        cancel: Arc<AtomicBool>,
    ) -> Result<Outcome, DbError>;

    /// Parses one statement; an edition with its own syntax overrides this.
    ///
    /// # Errors
    /// A 4QL syntax error.
    fn parse(&self, text: &str) -> Result<Statement, FqlError> {
        crate::fql::parse(text)
    }

    /// The engine of the `default` database (users and tokens).
    fn default_engine(&self) -> &Arc<Engine>;

    /// Every open engine (periodic index saves, shutdown).
    fn open_engines(&self) -> Vec<Arc<Engine>>;

    /// Whether this edition lets `user` in.
    fn may_log_in(&self, user: &str) -> bool;

    /// Whether `user`, with the global `role`, may write somewhere and so send a binary ahead of
    /// its statement (HTTP uploads). The statement itself checks the role again.
    fn may_upload(&self, _user: &str, role: Role) -> bool {
        role != Role::Read
    }

    /// Authenticates a password against the accounts of `database` (local auth, FR-128).
    fn authenticate_in(
        &self,
        _database: &str,
        user: &str,
        password: &str,
    ) -> Result<Role, DbError> {
        self.default_engine().authenticate(user, password)
    }

    /// Authenticates a token against the tokens of `database` (local auth, FR-128).
    fn authenticate_token_in(
        &self,
        _database: &str,
        token: &str,
    ) -> Result<(String, Role), DbError> {
        self.default_engine().authenticate_token(token)
    }

    /// Whether `user` may log in to `database` (local auth, FR-128).
    fn may_log_in_database(&self, _database: &str, user: &str) -> bool {
        self.may_log_in(user)
    }
}

/// The community host: the `default` database and the `admin` account.
#[derive(Debug, Clone)]
pub struct SingleDatabase(pub Arc<Engine>);

impl Host for SingleDatabase {
    fn execute(
        &self,
        stmt: &Statement,
        session: &mut Session,
        params: &Params,
        io: Option<&mut dyn BinaryIo>,
        cancel: Arc<AtomicBool>,
    ) -> Result<Outcome, DbError> {
        let other = |d: &str| d != DEFAULT_DATABASE;
        if stmt.database.as_deref().is_some_and(other) || other(&session.database) {
            return Err(DbError::new(
                "4QL-EDITION",
                &[("name", "IN DATABASE".into())],
            ));
        }
        self.0
            .execute_with_cancel(stmt, session, params, io, cancel)
    }

    fn default_engine(&self) -> &Arc<Engine> {
        &self.0
    }

    fn open_engines(&self) -> Vec<Arc<Engine>> {
        vec![Arc::clone(&self.0)]
    }

    fn may_log_in(&self, user: &str) -> bool {
        user == "admin"
    }
}
