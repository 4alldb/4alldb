// SPDX-License-Identifier: AGPL-3.0-only
//! Interactive editor: contextual completion, history hints, highlighting, and the pager.

use crate::{BOLD, DIM, RESET, repl};
use fouralldb_core::i18n::{Lang, t};
use std::io::{IsTerminal, Write};

/// Prints `shown`; on a terminal, output taller than the screen goes through `$PAGER`.
/// `plain` is the text without color, used to count lines.
/// Whether long output may go through the pager.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Paging {
    Off,
    On,
}

pub(crate) fn show(shown: &str, plain: &str, paging: Paging) {
    let rows = std::io::stdout()
        .is_terminal()
        .then(|| terminal_size::terminal_size().map(|(_, h)| usize::from(h.0)))
        .flatten();
    if paging == Paging::On && repl::needs_pager(plain, rows) {
        let cmd = repl::pager_command(std::env::var("PAGER").ok().as_deref());
        let spawned = std::process::Command::new(&cmd[0])
            .args(&cmd[1..])
            .stdin(std::process::Stdio::piped())
            .spawn();
        if let Ok(mut child) = spawned {
            if let Some(mut stdin) = child.stdin.take() {
                // A pager the user quits early closes the pipe: that is not an error.
                if let Err(e) = stdin.write_all(shown.as_bytes())
                    && e.kind() != std::io::ErrorKind::BrokenPipe
                {
                    eprintln!("{e}");
                }
            }
            let _ = child.wait();
            return;
        }
    }
    print!("{shown}");
}

/// Shell helper: contextual completion, history hints, syntax highlighting.
pub(crate) struct Shell {
    pub(crate) collections: std::cell::RefCell<Vec<String>>,
    pub(crate) color: bool,
    pub(crate) hinter: rustyline::hint::HistoryHinter,
}

impl rustyline::completion::Completer for Shell {
    type Candidate = String;
    fn complete(
        &self,
        line: &str,
        pos: usize,
        _: &rustyline::Context<'_>,
    ) -> rustyline::Result<(usize, Vec<String>)> {
        Ok(repl::complete_at(line, pos, &self.collections.borrow()))
    }
}

impl rustyline::hint::Hinter for Shell {
    type Hint = String;
    fn hint(&self, line: &str, pos: usize, ctx: &rustyline::Context<'_>) -> Option<String> {
        self.hinter.hint(line, pos, ctx)
    }
}

impl rustyline::highlight::Highlighter for Shell {
    // ohmyrust:allow RAW_BOOL_PARAM reason="signature fixed by the rustyline Highlighter trait; cannot change the bool"
    fn highlight_prompt<'b, 's: 'b, 'p: 'b>(
        &'s self,
        prompt: &'p str,
        default: bool,
    ) -> std::borrow::Cow<'b, str> {
        let _ = default;
        if self.color {
            std::borrow::Cow::Owned(format!("{BOLD}{prompt}{RESET}"))
        } else {
            std::borrow::Cow::Borrowed(prompt)
        }
    }

    fn highlight<'l>(&self, line: &'l str, _: usize) -> std::borrow::Cow<'l, str> {
        if self.color {
            std::borrow::Cow::Owned(repl::highlight(line))
        } else {
            std::borrow::Cow::Borrowed(line)
        }
    }

    fn highlight_hint<'h>(&self, hint: &'h str) -> std::borrow::Cow<'h, str> {
        if self.color {
            std::borrow::Cow::Owned(format!("{DIM}{hint}{RESET}"))
        } else {
            std::borrow::Cow::Borrowed(hint)
        }
    }

    fn highlight_char(&self, _: &str, _: usize, _: rustyline::highlight::CmdKind) -> bool {
        self.color
    }
}

// Each Enter returns the line; the shell keeps a buffer and shows a continuation prompt (psql style).
impl rustyline::validate::Validator for Shell {}

impl rustyline::Helper for Shell {}

/// Completes at the first Ctrl-C, which asks the server to stop the statement. A second Ctrl-C
/// leaves the program at once, for a server that does not answer.
pub(crate) async fn first_ctrl_c() {
    if tokio::signal::ctrl_c().await.is_ok() {
        tokio::spawn(async {
            if tokio::signal::ctrl_c().await.is_ok() {
                std::process::exit(130);
            }
        });
    }
}

/// Password prompt that echoes `*`.
struct Masked;
impl rustyline::completion::Completer for Masked {
    type Candidate = String;
}
impl rustyline::hint::Hinter for Masked {
    type Hint = String;
}
impl rustyline::validate::Validator for Masked {}
impl rustyline::highlight::Highlighter for Masked {
    fn highlight<'l>(&self, line: &'l str, _pos: usize) -> std::borrow::Cow<'l, str> {
        std::borrow::Cow::Owned("*".repeat(line.chars().count()))
    }
    fn highlight_char(
        &self,
        _line: &str,
        _pos: usize,
        _kind: rustyline::highlight::CmdKind,
    ) -> bool {
        true
    }
}
impl rustyline::Helper for Masked {}

pub(crate) fn ask_user(lang: Lang) -> Option<String> {
    let mut rl = rustyline::DefaultEditor::new().ok()?;
    let u = rl.readline(&t(lang, "cli.user", &[])).ok()?;
    let u = u.trim().to_owned();
    (!u.is_empty()).then_some(u)
}

pub(crate) fn ask_password(lang: Lang) -> Option<String> {
    if let Ok(p) = std::env::var("FOURALLDB_PASSWORD") {
        return Some(p);
    }
    if !std::io::stdin().is_terminal() {
        let mut s = String::new();
        std::io::stdin().read_line(&mut s).ok()?;
        return Some(s.trim_end_matches(['\n', '\r']).to_owned());
    }
    let mut rl = rustyline::Editor::<Masked, rustyline::history::DefaultHistory>::new().ok()?;
    rl.set_helper(Some(Masked));
    rl.readline(&t(lang, "cli.password", &[])).ok()
}
