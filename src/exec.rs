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
use crate::redirect::{self, Redirected};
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
    let builtin = words.first().and_then(|name| builtins::find(name));

    let mut redirected = Redirected::default();
    if let Err(err) = redirected.apply(shell, &command.redirects) {
        return redirection_failure(shell, &err, builtin.is_some_and(|found| found.special));
    }
    if let Some(builtin) = builtin {
        return (builtin.run)(shell, &words[1..]);
    }
    if words.is_empty() {
        shell.last_status = 0;
        return Flow::Continue;
    }

    let started = start(shell, words);
    // 待つ間は、リダイレクト先を開いておかない。名前つきパイプの相手が終われなくなる。
    drop(redirected);
    shell.last_status = match started {
        Ok(pid) => {
            let ended = process::wait(pid);
            if shell.interactive && ended == Ended::Signaled(libc::SIGINT) {
                return interrupted(shell);
            }
            ended.status()
        }
        Err(status) => status,
    };
    Flow::Continue
}

/// 外部コマンドを起動し、プロセス番号を返す。起動できなければ、終了ステータスを返す。
fn start(shell: &Shell, words: Vec<OsString>) -> Result<libc::pid_t, u8> {
    let name = words[0].clone();
    let Some(program) = find_program(shell, &name) else {
        shell.error(format_args!("{}: command not found", name.display()));
        return Err(NOT_FOUND);
    };
    let started = Image::new(program, words, &shell.env).and_then(|image| image.spawn());
    started.map_err(|err| {
        shell.error(format_args!("{}: {}", name.display(), describe(&err)));
        match err.kind() {
            ErrorKind::NotFound => NOT_FOUND,
            _ => NOT_EXECUTABLE,
        }
    })
}

/// リダイレクトの失敗。コマンドは実行しない(XCU 2.8.1)。
fn redirection_failure(shell: &mut Shell, err: &redirect::Failure, special: bool) -> Flow {
    // 名前つきパイプの相手を待つ間に、Ctrl-C が押された。
    if shell.interactive && err.error.kind() == ErrorKind::Interrupted {
        return interrupted(shell);
    }
    shell.error(err);
    if special {
        return builtins::special_failure(shell, 1);
    }
    shell.last_status = 1;
    Flow::Continue
}

/// Ctrl-C で止まった。端末に出た `^C` の次の行から、プロンプトを出す。
fn interrupted(shell: &mut Shell) -> Flow {
    message::write("\n");
    shell.last_status = 128 + libc::SIGINT as u8;
    Flow::Interrupted
}
