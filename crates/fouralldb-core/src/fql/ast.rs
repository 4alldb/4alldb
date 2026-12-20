// SPDX-License-Identifier: AGPL-3.0-only
//! 4QL abstract syntax tree (`docs/spec/4ql.ebnf`).

use crate::blob::Level;
use crate::doc::DocPath;
use serde_json::Value;

/// A literal value or a `$name` parameter (bound at execution, FR-43).
#[derive(Debug, Clone, PartialEq)]
pub enum Arg {
    /// Inline value.
    Lit(Value),
    /// Parameter name and byte offset of `$name`.
    Param(String, usize),
}

/// Verbosity levels (FR-49).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Verbosity {
    /// Count and IDs only.
    Quiet,
    /// Requested fields (default).
    Brief,
    /// All four parts.
    Full,
    /// Full plus plan, timings and scores.
    Debug,
}

impl Verbosity {
    /// Parses a level name (case-insensitive).
    pub fn parse(s: &str) -> Option<Verbosity> {
        Some(match s.to_ascii_lowercase().as_str() {
            "quiet" => Verbosity::Quiet,
            "brief" => Verbosity::Brief,
            "full" => Verbosity::Full,
            "debug" => Verbosity::Debug,
            _ => return None,
        })
    }
    /// Lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Verbosity::Quiet => "quiet",
            Verbosity::Brief => "brief",
            Verbosity::Full => "full",
            Verbosity::Debug => "debug",
        }
    }
}

/// Output format (FR-50).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Text tables.
    Text,
    /// JSON.
    Json,
}

/// Per-statement options.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Options {
    /// VERBOSITY.
    pub verbosity: Option<Verbosity>,
    /// LANGUAGE tag as written.
    pub language: Option<String>,
    /// FORMAT.
    pub format: Option<Format>,
}

/// A parsed statement.
#[derive(Debug, Clone, PartialEq)]
pub struct Statement {
    /// EXPLAIN prefix.
    pub explain: bool,
    /// `IN DATABASE d` prefix (FR-86); `None` = the session database.
    pub database: Option<String>,
    /// The statement proper.
    pub kind: Stmt,
    /// Options.
    pub options: Options,
}

/// Roles (FR-58).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    /// Read only.
    Read,
    /// Read and write data.
    Write,
    /// Everything.
    Admin,
}

impl Role {
    /// Parses a role name.
    pub fn parse(s: &str) -> Option<Role> {
        Some(match s.to_ascii_lowercase().as_str() {
            "read" => Role::Read,
            "write" => Role::Write,
            "admin" => Role::Admin,
            _ => return None,
        })
    }
    /// Lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Read => "read",
            Role::Write => "write",
            Role::Admin => "admin",
        }
    }
}

/// Text that may come from a `$$` block or string, with its byte offset in the statement.
#[derive(Debug, Clone, PartialEq)]
pub struct Text {
    /// The value.
    pub arg: Arg,
    /// Offset where the text content starts (for error positions inside it).
    pub offset: usize,
}

/// BINARY STREAM clause.
#[derive(Debug, Clone, PartialEq)]
pub struct BinarySpec {
    /// Local file name (client side) or upload name.
    pub source: Arg,
    /// Compression level.
    pub compression: Option<Level>,
}

crate::flag::flag_enum! {
    /// Whether a graph `MATCH` that finds nothing is an error.
    pub enum RequireMatch {
        /// Store and warn (`4QL-GRAPH-NO-MATCH`).
        No,
        /// `REQUIRE MATCH`: fail and store nothing (`4QL-GRAPH-REQUIRED`).
        Yes,
    }
}

/// What `EVIDENCE` does.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(missing_docs, reason = "documented in docs/spec/4ql.ebnf")]
pub enum DeriveCmd {
    Regenerate {
        collection: Option<String>,
    },
    Secret {
        collection: String,
        path: String,
        mark: bool,
    },
    ShowSecrets {
        collection: Option<String>,
    },
    ShowRules {
        collection: Option<String>,
    },
    Status,
    Rebuild {
        collection: Option<String>,
    },
    Rule {
        path: String,
        collection: String,
        pin: bool,
    },
}

/// `EVIDENCE` subcommands (ADR-0034).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvidenceCmd {
    /// Mode, key, size and latest checkpoint (read).
    Status,
    /// Signs the current root (admin).
    Checkpoint,
    /// Recomputes every record hash and the tree (admin).
    Check(Option<String>),
}

/// The parts of one inserted record.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordParts {
    /// DOC.
    pub doc: Arg,
    /// NOTE.
    pub note: Text,
    /// GRAPH; absent when the record leaves it to the generated graph (ADR-0041).
    pub graph: Option<Text>,
    /// `NO AUTO` after the GRAPH text: no generated complement.
    pub no_auto: bool,
    /// BINARY STREAM.
    pub binary: Option<BinarySpec>,
    /// `REQUIRE MATCH` after the GRAPH text (F1.2).
    pub require: RequireMatch,
    /// System-written `_origin` (IMPORT only; no 4QL syntax sets it, ADR-0022).
    pub origin: Option<Value>,
}

/// Comparison operators in DOC conditions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpOp {
    /// `=`
    Eq,
    /// `!=` / `<>`
    Ne,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
}

/// FIND / UPDATE / DELETE conditions (FR-44).
#[derive(Debug, Clone, PartialEq)]
pub enum Cond {
    /// OR.
    Or(Vec<Cond>),
    /// AND.
    And(Vec<Cond>),
    /// NOT.
    Not(Box<Cond>),
    /// `DOC.path op value`.
    Cmp(DocPath, CmpOp, Arg),
    /// `DOC.path IN [values]`.
    In(DocPath, Vec<Arg>),
    /// `DOC.path CONTAINS value` (array element or substring).
    Contains(DocPath, Arg),
    /// `DOC.path EXISTS`.
    Exists(DocPath),
    /// `NOTE NEAR text [USING mode] [MIN SCORE x] [TOP k]`.
    Near {
        /// Query text.
        text: Arg,
        /// How records are scored (ADR-0024).
        mode: NearMode,
        /// Minimum score.
        min_score: Option<Arg>,
        /// Candidate count from the vector index.
        top: Option<Arg>,
    },
    /// `GRAPH MATCH pattern` with `self` bound to the record's anchor.
    GraphMatch {
        /// Pattern text.
        pattern: String,
        /// Offset of the pattern in the statement.
        offset: usize,
        /// `WITH DERIVED`: the match also sees the derived layer (FR-107).
        derived: bool,
    },
    /// `ID = value`.
    IdEq(Arg),
    /// A condition on the records of one JOIN alias (FR-135); `at` is where the alias is written.
    Joined {
        /// The alias.
        alias: String,
        /// The condition, as on a record of that collection.
        cond: Box<Cond>,
        /// Byte offset of the alias.
        at: usize,
    },
}

/// What a statement selects.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// One record.
    Id(Arg),
    /// Matching records.
    Where(Cond),
    /// Every record (explicit, FR-46).
    All,
}

/// What a statement addresses (FR-66; ADR-0013).
#[derive(Debug, Clone, PartialEq)]
pub enum Scope {
    /// One collection.
    One(String),
    /// Explicit collections.
    List(Vec<String>),
    /// Quoted pattern with `*` wildcard.
    Pattern(String),
    /// Pattern coming from a `$param`.
    PatternArg(String),
    /// Every collection.
    All,
}

impl Scope {
    /// True when the statement addresses more than one collection (or a pattern).
    pub fn is_multi(&self) -> bool {
        !matches!(self, Scope::One(_))
    }

    /// The single collection name, when the scope is exactly one.
    pub fn one(&self) -> Option<&str> {
        match self {
            Scope::One(n) => Some(n),
            _ => None,
        }
    }
}

/// RETURN projections.
#[derive(Debug, Clone, PartialEq)]
pub enum Projection {
    /// `DOC.path`.
    Path(DocPath),
    /// Whole document.
    Doc,
    /// Note text (`NOTE`).
    Note,
    /// Note passages with model, source and language (`NOTE.passages`).
    NotePassages,
    /// Owned graph.
    Graph,
    /// Search score.
    Score,
    /// Record ID.
    Id,
    /// Binary metadata, or one field.
    Binary(Option<String>),
    /// Name of the collection the row came from (FR-66).
    Collection,
    /// Owner of a graph element or passage (FR-74).
    Owner,
    /// A projection of the records matched by one JOIN alias (FR-134).
    Joined(String, Box<Projection>),
}

/// How the documents of a JOIN are compared (ADR-0050).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinUsing {
    /// Equal after normalization, or strictly equal under masks.
    Exact,
    /// Similar text (`USING FUZZY`).
    Fuzzy,
    /// Similar meaning (`USING NEAR`).
    Near,
}

/// One `outer.DOC.path = inner.DOC.path` of an `ON`.
#[derive(Debug, Clone, PartialEq)]
pub struct JoinOn {
    /// Alias of the root or of an earlier join.
    pub outer: String,
    /// Path in the outer document.
    pub outer_path: DocPath,
    /// Path in the joined document.
    pub inner_path: DocPath,
}

/// `[LEFT] JOIN collection [AS alias] [ON ...] [USING ...]` (FR-133).
#[derive(Debug, Clone, PartialEq)]
pub struct Join {
    /// `LEFT`: keep the outer record without a match.
    pub left: bool,
    /// Joined collection.
    pub collection: String,
    /// Its alias (the collection name when `AS` is absent).
    pub alias: String,
    /// Equalities; empty when the edition derives them (FR-140).
    pub on: Vec<JoinOn>,
    /// Comparison.
    pub using: JoinUsing,
    /// `MIN SCORE` of `FUZZY`/`NEAR`.
    pub min_score: Option<Arg>,
    /// Byte offset of `JOIN`.
    pub at: usize,
}

/// The joins of a statement and the alias of its root collection.
#[derive(Debug, Clone, PartialEq)]
pub struct JoinSpec {
    /// Alias of the collection after `IN`/`FROM`/`UPDATE`.
    pub root: String,
    /// At most [`MAX_JOINS`].
    pub joins: Vec<Join>,
}

/// Joins in one statement.
pub const MAX_JOINS: usize = 4;

/// ORDER BY keys.
#[derive(Debug, Clone, PartialEq)]
pub enum OrderKey {
    /// Document path.
    Path(DocPath),
    /// SCORE.
    Score,
    /// ID.
    Id,
}

/// `FIND <kind>` target (FR-74); the word is contextual, not reserved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindKind {
    /// `FIND COLLECTIONS` — catalog of collections (FR-74).
    Collections,
    /// `FIND BINARIES` — deduplicated binaries (FR-74).
    Binaries,
    /// `FIND INDEXES` — secondary indexes (FR-74).
    Indexes,
    /// `FIND NODES` — property graph nodes (FR-74).
    Nodes,
    /// `FIND RELATIONSHIPS` — property graph relationships (FR-74).
    Relationships,
    /// `FIND PASSAGES` — note passages (FR-74).
    Passages,
    /// `FIND CHUNKS` — binary chunks, read-only (FR-74).
    Chunks,
}

impl FindKind {
    /// Lowercase name used in summaries and error messages.
    pub fn as_str(self) -> &'static str {
        match self {
            FindKind::Collections => "collections",
            FindKind::Binaries => "binaries",
            FindKind::Indexes => "indexes",
            FindKind::Nodes => "nodes",
            FindKind::Relationships => "relationships",
            FindKind::Passages => "passages",
            FindKind::Chunks => "chunks",
        }
    }
}

/// FIND statement.
#[derive(Debug, Clone, PartialEq)]
pub struct Find {
    /// Where the statement looks (FR-66).
    pub scope: Scope,
    /// Read-only kind (FR-74); `None` = record search over `scope`.
    pub kind: Option<FindKind>,
    /// WHERE.
    pub filter: Option<Cond>,
    /// RETURN (empty = default projection).
    pub ret: Vec<Projection>,
    /// ORDER BY (key, descending).
    pub order: Vec<(OrderKey, bool)>,
    /// SKIP.
    pub skip: Option<Arg>,
    /// LIMIT.
    pub limit: Option<Arg>,
    /// JOIN clauses (FR-133).
    pub join: Option<Box<JoinSpec>>,
}

/// UPDATE actions (FR-47).
#[derive(Debug, Clone, PartialEq)]
pub enum UpdateAction {
    /// `SET DOC.path = value`.
    Set(DocPath, Arg),
    /// `UNSET DOC.path`.
    Unset(DocPath),
    /// `REPLACE DOC {...}`.
    ReplaceDoc(Arg),
    /// `NOTE ...`.
    Note(Text),
    /// `GRAPH ...`.
    Graph(Text, RequireMatch, bool),
    /// `BINARY STREAM ...`.
    Binary(BinarySpec),
    /// `REMOVE BINARY`.
    RemoveBinary,
}

/// Session settings.
#[derive(Debug, Clone, PartialEq)]
pub enum Setting {
    /// SET VERBOSITY.
    Verbosity(Verbosity),
    /// SET LANGUAGE.
    Language(String),
    /// SET FORMAT.
    Format(Format),
}

impl Stmt {
    /// True for pure reads that can be abandoned at any moment without leaving anything half done
    /// (`FIND`, `CYPHER`): the server answers a client cancel at once instead of waiting.
    pub fn cancellable_read(&self) -> bool {
        matches!(self, Stmt::Find(_) | Stmt::Cypher { .. })
    }
}

/// Statement kinds.
#[derive(Debug, Clone, PartialEq)]
#[allow(
    missing_docs,
    reason = "variants and fields follow the 4QL grammar documented in docs/spec/4ql.ebnf"
)]
pub enum Stmt {
    /// Syntax another edition parses and runs (`Host::parse`, ADR-0026); never built here.
    Extension {
        name: &'static str,
        body: String,
    },
    CreateDatabase {
        name: String,
        if_not_exists: bool,
    },
    DropDatabase {
        name: String,
        confirm: Arg,
    },
    ShowDatabases,
    /// `SHOW SLOW`: recent slow statements (NFR-07).
    ShowSlow,
    Use {
        name: String,
    },
    Grant {
        role: Role,
        database: String,
        user: String,
    },
    Revoke {
        database: String,
        user: String,
    },
    CreateCollection {
        name: String,
        if_not_exists: bool,
        compression: Option<Level>,
    },
    AlterCollection {
        name: String,
        compression: Level,
    },
    DropCollection {
        name: String,
        if_exists: bool,
    },
    ShowCollections,
    Describe {
        name: String,
    },
    CreateIndex {
        unique: bool,
        name: Option<String>,
        collection: String,
        path: DocPath,
    },
    RebuildIndex {
        name: String,
        collection: String,
    },
    DropIndex {
        name: String,
        collection: String,
    },
    ShowIndexes {
        collection: String,
    },
    Insert {
        collection: String,
        records: Vec<RecordParts>,
    },
    Find(Find),
    Get {
        collection: String,
        id: Arg,
        ret: Vec<Projection>,
    },
    Update {
        scope: Scope,
        target: Target,
        if_version: Option<Arg>,
        actions: Vec<UpdateAction>,
        expect: Option<Arg>,
        max: Option<Arg>,
        /// JOIN clauses that select the root records (FR-138).
        join: Option<Box<JoinSpec>>,
    },
    Delete {
        scope: Scope,
        target: Target,
        expect: Option<Arg>,
        max: Option<Arg>,
        /// JOIN clauses that select the root records (FR-138).
        join: Option<Box<JoinSpec>>,
    },
    /// `GRAPH WRITE $$cypher$$ [EXPECT n] [MAX n] [FORCE]` (FR-72; ADR-0014).
    GraphWrite {
        text: Text,
        expect: Option<Arg>,
        max: Option<Arg>,
        force: bool,
    },
    FetchBinary {
        collection: String,
        id: Arg,
        range: Option<(Arg, Arg)>,
        to: Option<Arg>,
    },
    Cypher {
        text: Text,
        /// `WITH DERIVED [FRESH]` (FR-107).
        derived: bool,
    },
    CreateUser {
        name: String,
        password: Arg,
        role: Role,
    },
    AlterUserRole {
        name: String,
        role: Role,
    },
    AlterUserPassword {
        name: String,
        password: Arg,
    },
    DropUser {
        name: String,
    },
    ShowUsers,
    CreateToken {
        user: String,
        expires: Option<Arg>,
    },
    RevokeToken {
        id: Arg,
    },
    ShowTokens {
        user: Option<String>,
    },
    Set(Setting),
    Help {
        topic: Option<String>,
    },
    Stats,
    /// `EVIDENCE STATUS | CHECKPOINT | CHECK [collection]` (ADR-0034).
    Evidence(EvidenceCmd),
    /// Control of the derived layer and of the secret quarantine (FR-105..FR-108).
    Derive(DeriveCmd),
    /// `SHOW ONTOLOGY [ON c]`: the static versioned ontology catalog (FR-134).
    ShowOntology {
        collection: Option<String>,
    },
    /// `CHECK GRAPH [ON c] [KIND k] [TOP n]`: ontology audit and metrics (FR-139).
    CheckGraph {
        collection: Option<String>,
        kind: Option<String>,
        top: Option<Arg>,
    },
    /// `DISCOVER [ON c] [KIND k] [TOP n]`: what the data says about itself (FR-109).
    Discover {
        collection: Option<String>,
        kind: Option<String>,
        top: Option<Arg>,
    },
    /// `RELATED TO c ID x [TOP n]`: records that share rare entities with one record (FR-110).
    Related {
        collection: String,
        id: Arg,
        top: Option<Arg>,
    },
    /// `PROVE INSIGHT id ON c` (ADR-0043, FR-112).
    ProveInsight {
        collection: String,
        id: Arg,
    },
    /// `PROVE RECORD FROM c ID x [WITH PAYLOAD]`.
    ProveRecord {
        collection: String,
        id: Arg,
        payload: bool,
    },
    /// `PROVE ABSENCE RECORD FROM c ID x`: the tombstone of a deleted record.
    ProveAbsence {
        collection: String,
        id: Arg,
    },
    /// `PROVE FIND IN c ... [WITH PAYLOAD]`: inclusion of each row (not of the ranking).
    ProveFind {
        find: Find,
        payload: bool,
    },
    Reindex {
        collection: Option<String>,
    },
    Compact,
    Backup {
        target: Arg,
        /// `BINARIES TO <dir|url>`: also mirror the external binaries (FR-89).
        binaries: Option<Arg>,
    },
    /// `EXPORT [scope] TO 'dir'` (FR-90).
    Export {
        scope: Option<Scope>,
        /// `WHERE`: export only the matching records (FR-90).
        filter: Option<Cond>,
        target: Arg,
    },
    /// `IMPORT FROM 'dir' [RENAME COLLECTION a TO b]... [DRY RUN]` (FR-91).
    Import {
        source: Arg,
        renames: Vec<(String, String)>,
        dry_run: bool,
    },
}

impl Stmt {
    /// Upper-case statement keyword(s) used by HELP and logs.
    pub fn name(&self) -> &'static str {
        match self {
            Stmt::Extension { name, .. } => name,
            Stmt::Export { .. } => "EXPORT",
            Stmt::Import { .. } => "IMPORT",
            Stmt::CreateDatabase { .. } => "CREATE DATABASE",
            Stmt::DropDatabase { .. } => "DROP DATABASE",
            Stmt::ShowDatabases => "SHOW DATABASES",
            Stmt::ShowSlow => "SHOW SLOW",
            Stmt::Use { .. } => "USE",
            Stmt::Grant { .. } => "GRANT",
            Stmt::Revoke { .. } => "REVOKE",
            Stmt::CreateCollection { .. } => "CREATE COLLECTION",
            Stmt::AlterCollection { .. } => "ALTER COLLECTION",
            Stmt::DropCollection { .. } => "DROP COLLECTION",
            Stmt::ShowCollections => "SHOW COLLECTIONS",
            Stmt::Describe { .. } => "DESCRIBE",
            Stmt::CreateIndex { .. } => "CREATE INDEX",
            Stmt::RebuildIndex { .. } => "REBUILD INDEX",
            Stmt::DropIndex { .. } => "DROP INDEX",
            Stmt::ShowIndexes { .. } => "SHOW INDEXES",
            Stmt::Insert { .. } => "INSERT",
            Stmt::Find(_) => "FIND",
            Stmt::Get { .. } => "GET",
            Stmt::Update { .. } => "UPDATE",
            Stmt::Delete { .. } => "DELETE",
            Stmt::GraphWrite { .. } => "GRAPH WRITE",
            Stmt::FetchBinary { .. } => "FETCH BINARY",
            Stmt::Cypher { .. } => "CYPHER",
            Stmt::CreateUser { .. } => "CREATE USER",
            Stmt::AlterUserRole { .. } | Stmt::AlterUserPassword { .. } => "ALTER USER",
            Stmt::DropUser { .. } => "DROP USER",
            Stmt::ShowUsers => "SHOW USERS",
            Stmt::CreateToken { .. } => "CREATE TOKEN",
            Stmt::RevokeToken { .. } => "REVOKE TOKEN",
            Stmt::ShowTokens { .. } => "SHOW TOKENS",
            Stmt::Set(_) => "SET",
            Stmt::Help { .. } => "HELP",
            Stmt::Stats => "STATS",
            Stmt::Evidence(_) => "EVIDENCE",
            Stmt::Derive(c) => match c {
                DeriveCmd::Regenerate { .. } => "REGENERATE GRAPH",
                DeriveCmd::Secret { mark: true, .. } => "MARK SECRET",
                DeriveCmd::Secret { .. } => "UNMARK SECRET",
                DeriveCmd::ShowSecrets { .. } => "SHOW SECRETS",
                DeriveCmd::ShowRules { .. } => "SHOW GRAPH RULES",
                DeriveCmd::Status | DeriveCmd::Rebuild { .. } => "DERIVE",
                DeriveCmd::Rule { pin: true, .. } => "PIN GRAPH RULE",
                DeriveCmd::Rule { .. } => "DROP GRAPH RULE",
            },
            Stmt::ShowOntology { .. } => "SHOW ONTOLOGY",
            Stmt::CheckGraph { .. } => "CHECK GRAPH",
            Stmt::Discover { .. } => "DISCOVER",
            Stmt::Related { .. } => "RELATED",
            Stmt::ProveInsight { .. }
            | Stmt::ProveRecord { .. }
            | Stmt::ProveAbsence { .. }
            | Stmt::ProveFind { .. } => "PROVE",
            Stmt::Reindex { .. } => "REINDEX",
            Stmt::Compact => "COMPACT",
            Stmt::Backup { .. } => "BACKUP",
        }
    }
}

/// Scoring of `NOTE NEAR` (ADR-0024).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NearMode {
    /// Vector and words together (default).
    #[default]
    Hybrid,
    /// Meaning only: cosine of the embeddings.
    Vector,
    /// Words only: BM25.
    Lexical,
}

impl NearMode {
    /// Stable name used in plans.
    pub fn name(self) -> &'static str {
        match self {
            NearMode::Hybrid => "hybrid",
            NearMode::Vector => "vector",
            NearMode::Lexical => "lexical",
        }
    }
}
