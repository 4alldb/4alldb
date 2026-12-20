// SPDX-License-Identifier: AGPL-3.0-only
//! Interactive shell logic (OR-08): login plan, input classification, prompts and meta-commands
//! in the style of psql and the Python/Node REPLs.

/// What the client must ask before connecting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginPlan {
    /// A token is enough.
    Token,
    /// User and password are known.
    Ready,
    /// Ask for the password (user known).
    AskPassword,
    /// Ask for the user, then the password.
    AskUserAndPassword,
    /// Non-interactive and no credentials: connect without login (only HELP works).
    Anonymous,
}

/// What the user already supplied for login, and whether someone can answer questions.
#[derive(Debug, Clone, Copy)]
pub struct Given {
    /// A user name was given.
    pub user: bool,
    /// A password was given.
    pub password: bool,
    /// A token was given.
    pub token: bool,
    /// A terminal or piped stdin is attached.
    pub interactive: bool,
}

/// Decides the login questions from what was given and whether a terminal is attached.
pub fn login_plan(given: Given) -> LoginPlan {
    let Given {
        user,
        password,
        token,
        interactive,
    } = given;
    match (token, user, password) {
        (true, _, _) => LoginPlan::Token,
        (false, true, true) => LoginPlan::Ready,
        (false, true, false) => LoginPlan::AskPassword,
        (false, false, _) if interactive => LoginPlan::AskUserAndPassword,
        (false, false, _) => LoginPlan::Anonymous,
    }
}

/// One unit of input read by the shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// Nothing to do.
    Empty,
    /// More lines are needed (open quote, `$$`, bracket, or an unfinished statement).
    Incomplete,
    /// Statements ready to run.
    Statements(Vec<String>),
    /// A meta-command such as `\d books`.
    Meta(Meta),
}

/// Meta-commands (psql style, plus `exit`/`quit`/`help` as in Python and Node).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Meta {
    /// `\q`, `exit`, `quit`, `exit()`, `quit()`.
    Quit,
    /// `\?`, `help` (no argument).
    Help,
    /// `\l`: list collections.
    List,
    /// `\l+`: list databases.
    Databases,
    /// `\db [name]`: switch to (or show) the current database (FR-85).
    Database(Option<String>),
    /// `\d` (list) or `\d name` (describe).
    Describe(Option<String>),
    /// `\du`: list users.
    Users,
    /// `\x`: toggle expanded (full) output.
    Expanded,
    /// `\json` / `\text`.
    Format(bool),
    /// `\lang tag`.
    Lang(String),
    /// `\i file`: run a script.
    Include(String),
    /// `\conninfo`.
    ConnInfo,
    /// `\v`, `\version`: client, server and protocol versions.
    Version,
    /// `\c [name]`: set (or clear) the current collection shown in the prompt.
    Use(Option<String>),
    /// `\timing`: show or hide the elapsed time.
    Timing,
    /// `\pager`: turn the pager on or off.
    Pager,
    /// Unknown meta-command.
    Unknown(String),
}

/// What Enter means for the buffered input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Submit {
    /// Wait for more when the statement is unfinished.
    Wait,
    /// Run what is there: Enter on an empty line during a continuation.
    Force,
}

/// Who is connected, for the prompt symbol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Account {
    /// Role admin (`#`).
    Admin,
    /// Any other role (`>`).
    Regular,
}

/// Which line of a statement is being typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Line {
    /// The first line.
    First,
    /// A continuation line.
    Continuation,
}

/// Classifies the accumulated input buffer. `force` is set when the user pressed Enter on an empty
/// line during a continuation: what is there runs even if the parser wants more.
pub fn classify(buffer: &str, submit: Submit) -> Input {
    let force = submit == Submit::Force;
    let text = buffer.trim();
    if text.is_empty() {
        return Input::Empty;
    }
    if !text.contains('\n')
        && let Some(m) = meta(text)
    {
        return Input::Meta(m);
    }
    let parts = fouralldb_core::fql::split_script(text);
    if parts.is_empty() {
        return Input::Empty;
    }
    // Multi-line input may still get optional clauses: it runs on ';' or an empty line (Python REPL).
    let multi_line_open = text.contains('\n') && !text.ends_with(';');
    if !force && (multi_line_open || parts.iter().any(|p| unfinished(p))) {
        return Input::Incomplete;
    }
    Input::Statements(parts)
}

/// True when the parser stopped because the text ended, not because of a wrong token.
fn unfinished(stmt: &str) -> bool {
    let Err(e) = fouralldb_core::fql::parse(stmt) else {
        return false;
    };
    let end = stmt.trim_end().len();
    e.code == "4QL-SYNTAX-002"
        || (e.len == 0 && e.offset >= end)
        || (e.offset + e.len >= end
            && (e.code == "4QL-DOC-JSON" || e.code == "4QL-RECORD-MISSING-PART"))
}

fn meta(line: &str) -> Option<Meta> {
    let line = line.trim_end_matches(';').trim();
    let lower = line.to_ascii_lowercase();
    match lower.as_str() {
        "exit" | "quit" | "exit()" | "quit()" | "\\q" | "\\quit" => return Some(Meta::Quit),
        "help" | "\\?" | "\\h" | "\\help" => return Some(Meta::Help),
        _ => {}
    }
    let rest = line.strip_prefix('\\')?;
    let (cmd, arg) = match rest.split_once(char::is_whitespace) {
        Some((c, a)) => (
            c.to_ascii_lowercase(),
            Some(a.trim().to_owned()).filter(|a| !a.is_empty()),
        ),
        None => (rest.to_ascii_lowercase(), None),
    };
    Some(match (cmd.as_str(), arg) {
        ("l+", _) => Meta::Databases,
        ("db", a) => Meta::Database(a),
        ("l" | "list", _) => Meta::List,
        ("d", a) => Meta::Describe(a),
        ("c", a) => Meta::Use(a),
        ("du", _) => Meta::Users,
        ("x", _) => Meta::Expanded,
        ("json", _) => Meta::Format(true),
        ("text", _) => Meta::Format(false),
        ("lang", Some(a)) => Meta::Lang(a),
        ("i" | "include", Some(a)) => Meta::Include(a),
        ("conninfo", _) => Meta::ConnInfo,
        ("v" | "version", _) => Meta::Version,
        ("timing", _) => Meta::Timing,
        ("pager", _) => Meta::Pager,
        _ => Meta::Unknown(line.to_owned()),
    })
}

#[cfg(test)]
/// The prompt: `4alldb=#` for admins, `4alldb=>` otherwise; `-#`/`->` on continuation lines.
pub fn prompt(account: Account, line: Line) -> String {
    prompt_in(account, line, None)
}

/// The prompt with the current collection: `4alldb(books)=# `.
pub fn prompt_in(account: Account, line: Line, collection: Option<&str>) -> String {
    format!(
        "4alldb{}{}{} ",
        collection.map_or_else(String::new, |c| format!("({c})")),
        if line == Line::Continuation { '-' } else { '=' },
        if account == Account::Admin { '#' } else { '>' }
    )
}

/// Prompt label: `db/collection`, or only the collection in `default` (FR-85).
pub fn location_label(database: Option<&str>, collection: Option<&str>) -> Option<String> {
    match (database.filter(|d| *d != "default"), collection) {
        (Some(d), c) => Some(format!("{d}/{}", c.unwrap_or_default())),
        (None, Some(c)) => Some(c.to_owned()),
        (None, None) => None,
    }
}

/// 4QL words the shell completes and highlights.
pub const KEYWORDS: &[&str] = &[
    "ALL",
    "ALTER",
    "AND",
    "AS",
    "ASC",
    "BACKUP",
    "BINARY",
    "BINARIES",
    "BY",
    "CHUNKS",
    "COLLECTION",
    "COLLECTIONS",
    "COMPACT",
    "COMPRESSION",
    "CONTAINS",
    "CREATE",
    "CYPHER",
    "DELETE",
    "DESC",
    "DESCRIBE",
    "DOC",
    "DROP",
    "EXISTS",
    "EXPECT",
    "EXPIRES",
    "EXPLAIN",
    "FETCH",
    "FIND",
    "FOR",
    "FORMAT",
    "FROM",
    "FUZZY",
    "GET",
    "GRAPH",
    "HELP",
    "ID",
    "IF",
    "IN",
    "INDEX",
    "INDEXES",
    "INSERT",
    "INTO",
    "JOIN",
    "LANGUAGE",
    "LEFT",
    "LIMIT",
    "MAX",
    "MATCH",
    "MIN",
    "NEAR",
    "NODES",
    "NOT",
    "NOTE",
    "ON",
    "OR",
    "ORDER",
    "PASSAGES",
    "PASSWORD",
    "RANGE",
    "REBUILD",
    "REINDEX",
    "REMOVE",
    "REPLACE",
    "RETURN",
    "RELATIONSHIPS",
    "REVOKE",
    "SCORE",
    "SET",
    "SHOW",
    "SKIP",
    "STATS",
    "STREAM",
    "TO",
    "TOKEN",
    "TOKENS",
    "TOP",
    "UNIQUE",
    "UNSET",
    "UPDATE",
    "USER",
    "USING",
    "VERBOSITY",
    "VERSION",
    "WHERE",
];

const META: &[&str] = &[
    "\\?",
    "\\c",
    "\\conninfo",
    "\\d",
    "\\i",
    "\\json",
    "\\l",
    "\\lang",
    "\\pager",
    "\\q",
    "\\text",
    "\\timing",
    "\\v",
    "\\version",
    "\\x",
];

const KW_COLOR: &str = "\x1b[1;34m";
const STR_COLOR: &str = "\x1b[32m";
const BLOCK_COLOR: &str = "\x1b[33m";

/// Colors a line being typed: keywords, quoted strings, `$$` Cypher blocks, meta-commands.
/// Only escape codes are added, so the text and the cursor positions stay the same.
pub fn highlight(line: &str) -> String {
    if line.trim_start().starts_with('\\') {
        return format!("{BOLD}{line}{RESET}");
    }
    let mut out = String::with_capacity(line.len() + 32);
    let mut i = 0;
    while i < line.len() {
        let rest = &line[i..];
        let c = rest.chars().next().unwrap_or_default();
        // shortcut: a quote has no escape sequence here; the 4QL lexer's rules apply on Enter.
        let span = if c == '\'' || c == '"' {
            let end = rest[1..].find(c).map_or(rest.len(), |p| p + 2);
            Some((end, STR_COLOR))
        } else if let Some(body) = rest.strip_prefix("$$") {
            let end = body.find("$$").map_or(rest.len(), |p| p + 4);
            Some((end, BLOCK_COLOR))
        } else if c.is_alphanumeric() || c == '_' {
            let end = rest
                .find(|d: char| !(d.is_alphanumeric() || d == '_'))
                .unwrap_or(rest.len());
            let word = &rest[..end];
            let after_dot = line[..i].ends_with('.');
            (!after_dot && KEYWORDS.contains(&word.to_ascii_uppercase().as_str()))
                .then_some((end, KW_COLOR))
                .or(Some((end, "")))
        } else {
            None
        };
        match span {
            Some((end, "")) => {
                out.push_str(&rest[..end]);
                i += end;
            }
            Some((end, color)) => {
                out.push_str(&format!("{color}{}{RESET}", &rest[..end]));
                i += end;
            }
            None => {
                out.push(c);
                i += c.len_utf8();
            }
        }
    }
    out
}

/// Completion at `pos`: meta-commands after `\`, collection names after `IN`/`FROM`/`INTO`/`\d`,
/// keywords (and collections) for any other word. Returns the start of the word and candidates.
pub fn complete_at(line: &str, pos: usize, collections: &[String]) -> (usize, Vec<String>) {
    let before = &line[..pos];
    let start = before
        .rfind(|c: char| !(c.is_alphanumeric() || c == '_' || c == '\\'))
        .map_or(0, |i| i + 1);
    let word = &before[start..];
    if word.starts_with('\\') {
        let m = META.iter().filter(|m| m.starts_with(word));
        return (start, m.map(|m| (*m).to_owned()).collect());
    }
    let prev = before[..start].split_whitespace().last().unwrap_or("");
    let mut names: Vec<String> = collections
        .iter()
        .filter(|c| c.starts_with(word))
        .cloned()
        .collect();
    names.sort();
    if ["IN", "FROM", "INTO", "\\d", "\\c"]
        .iter()
        .any(|k| prev.eq_ignore_ascii_case(k))
    {
        return (start, names);
    }
    if word.is_empty() {
        return (start, Vec::new());
    }
    let up = word.to_ascii_uppercase();
    let mut out: Vec<String> = KEYWORDS
        .iter()
        .filter(|k| k.starts_with(&up))
        .map(|k| (*k).to_owned())
        .collect();
    out.extend(names);
    (start, out)
}

/// Removes the elapsed time (`   (12,3 ms)`, `(1.2 s)`, ...) the server appends to the last line of a text response.
/// A last line that is only the timing disappears; any other text is returned unchanged.
pub fn strip_timing(text: &str) -> String {
    let body = text.strip_suffix('\n').unwrap_or(text);
    let (head, last) = body.rsplit_once('\n').map_or(("", body), |(h, l)| (h, l));
    let is_timing = |inner: &str| {
        inner.split_once(' ').is_some_and(|(n, unit)| {
            ["µs", "ms", "s", "min", "h", "d"].contains(&unit)
                && !n.is_empty()
                && n.chars()
                    .all(|c| c.is_ascii_digit() || c == '.' || c == ',')
        })
    };
    let Some(open) = last.rfind('(') else {
        return text.to_owned();
    };
    let Some(inner) = last[open + 1..].strip_suffix(')') else {
        return text.to_owned();
    };
    if !is_timing(inner) {
        return text.to_owned();
    }
    let kept = last[..open].trim_end();
    let mut out = String::with_capacity(text.len());
    if !head.is_empty() || body.contains('\n') {
        out.push_str(head);
        out.push('\n');
    }
    if !kept.is_empty() {
        out.push_str(kept);
        out.push('\n');
    }
    out
}

/// True when `text` is taller than the terminal (`rows` = its height, if known).
pub fn needs_pager(text: &str, rows: Option<usize>) -> bool {
    rows.is_some_and(|r| text.lines().count() >= r)
}

/// The pager command from `$PAGER` (split on spaces, never through a shell); `less -FRX` otherwise.
pub fn pager_command(env: Option<&str>) -> Vec<String> {
    let parts: Vec<String> = env
        .map(|e| e.split_whitespace().map(str::to_owned).collect())
        .unwrap_or_default();
    if parts.is_empty() {
        vec!["less".to_owned(), "-FRX".to_owned()]
    } else {
        parts
    }
}

const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// Adds ANSI color to a server-rendered table: bold header, dim nulls, cyan UUIDs.
/// Text without those features comes back unchanged, so non-table output is safe to pass.
pub fn colorize(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = String::with_capacity(text.len() + 64);
    for (i, line) in lines.iter().enumerate() {
        let is_rule = |l: &str| !l.is_empty() && l.chars().all(|c| c == '-' || c == '+');
        if lines.get(i + 1).is_some_and(|n| is_rule(n)) && !is_rule(line) {
            out.push_str(&format!("{BOLD}{line}{RESET}"));
        } else {
            let mut rest = *line;
            while !rest.is_empty() {
                if let Some(head) = rest.get(..36).filter(|h| is_uuid(h)) {
                    out.push_str(&format!("{CYAN}{head}{RESET}"));
                    rest = &rest[36..];
                } else if let Some(r) = rest.strip_prefix('\u{2205}') {
                    out.push_str(&format!("{DIM}\u{2205}{RESET}"));
                    rest = r;
                } else {
                    let c = rest.chars().next().unwrap_or_default();
                    out.push(c);
                    rest = &rest[c.len_utf8()..];
                }
            }
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests;
