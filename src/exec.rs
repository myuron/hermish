//! 構文木をたどって実行する(XCU 2.9)。
//!
//! `support::check` を通ったものだけを受け取る。

use std::ffi::OsString;
use std::io::ErrorKind;

use hermish::syntax::ast::{AndOr, Command, CommandKind, Connector, List, Pipeline};

use crate::builtins::{self, Flow};
use crate::expand;
use crate::message::{self, describe};
use crate::process::{self, Ended, Image};
use crate::search::find_program;
use crate::shell::Shell;

const NOT_EXECUTABLE: u8 = 126;
const NOT_FOUND: u8 = 127;

/// 左から順に実行する。終了ステータスは `shell.last_status` に入る。
pub fn list(shell: &mut Shell, list: &List) -> Flow {
    for item in &list.items {
        match and_or(shell, &item.and_or) {
            Flow::Continue => {}
            stop => return stop,
        }
    }
    Flow::Continue
}

fn and_or(shell: &mut Shell, and_or: &AndOr) -> Flow {
    let mut flow = pipeline(shell, &and_or.first);
    for (connector, next) in &and_or.rest {
        if !matches!(flow, Flow::Continue) {
            break;
        }
        let wanted = match connector {
            Connector::And => shell.last_status == 0,
            Connector::Or => shell.last_status != 0,
        };
        if wanted {
            flow = pipeline(shell, next);
        }
    }
    flow
}

fn pipeline(shell: &mut Shell, pipeline: &Pipeline) -> Flow {
    let flow = command(shell, &pipeline.commands[0]);
    if pipeline.negated && matches!(flow, Flow::Continue) {
        shell.last_status = u8::from(shell.last_status == 0);
    }
    flow
}

fn command(shell: &mut Shell, command: &Command) -> Flow {
    let CommandKind::Simple(simple) = &command.kind else {
        unreachable!("support::check() rejects other commands");
    };
    shell.line = command.line;
    let words = expand::words(&simple.words);
    if let Some(builtin) = builtins::find(&words[0]) {
        return builtin(shell, &words[1..]);
    }

    let ended = run(shell, words);
    shell.last_status = ended.status();
    if shell.interactive && ended == Ended::Signaled(libc::SIGINT) {
        message::write("\n");
        return Flow::Interrupted;
    }
    Flow::Continue
}

/// 外部コマンドを実行し、終わり方を返す。`words` は、コマンド名と引数。
fn run(shell: &Shell, words: Vec<OsString>) -> Ended {
    let name = words[0].clone();
    let Some(program) = find_program(shell, &name) else {
        shell.error(format_args!("{}: command not found", name.display()));
        return Ended::Exited(NOT_FOUND);
    };
    let result = Image::new(program, words, &shell.env)
        .and_then(|image| image.spawn())
        .and_then(process::wait);
    result.unwrap_or_else(|err| {
        shell.error(format_args!("{}: {}", name.display(), describe(&err)));
        Ended::Exited(match err.kind() {
            ErrorKind::NotFound => NOT_FOUND,
            _ => NOT_EXECUTABLE,
        })
    })
}
