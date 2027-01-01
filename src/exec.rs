//! 構文木をたどって実行する(XCU 2.9)。
//!
//! `support::check` を通ったものだけを受け取る。

use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::os::fd::OwnedFd;

use hermish::syntax::ast::{AndOr, Assignment, Command, CommandKind, Connector, List, Pipeline};

use crate::builtins::{self, Builtin, Flow};
use crate::message::{self, describe};
use crate::process::{self, Ended, Image};
use crate::redirect::{self, Redirected};
use crate::search::find_program;
use crate::shell::Shell;
use crate::{expand, fd, signals};

const FAILED: Ended = Ended::Exited(1);
const NOT_EXECUTABLE: Ended = Ended::Exited(126);
const NOT_FOUND: Ended = Ended::Exited(127);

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
    let flow = match &pipeline.commands[..] {
        [only] => command(shell, only),
        commands => connected(shell, commands),
    };
    if pipeline.negated && matches!(flow, Flow::Continue) {
        shell.last_status = u8::from(shell.last_status == 0);
    }
    flow
}

/// `|` でつないだコマンド。どれも子プロセスで動かし、全部が終わるまで待つ。
fn connected(shell: &mut Shell, commands: &[Command]) -> Flow {
    let mut children = Vec::with_capacity(commands.len());
    let mut input = None;
    for (i, command) in commands.iter().enumerate() {
        shell.line = command.line;
        let mut ends = Ends {
            input: input.take(),
            ..Ends::default()
        };
        if i + 1 < commands.len() {
            match fd::pipe() {
                Ok((reader, writer)) => {
                    ends.next = Some(reader);
                    ends.output = Some(writer);
                }
                Err(err) => {
                    shell.error(format_args!("cannot create a pipe: {}", describe(&err)));
                    children.push(Err(FAILED));
                    break;
                }
            }
        }
        let started = launch(shell, &Simple::new(command), &mut ends);
        children.push(started);
        input = ends.next;
    }
    // 途中でやめたときも、前のコマンドが書き込みで止まらないように閉じておく。
    drop(input);

    // 終了ステータスは最後のコマンドのものでも、全部を待つ。
    let mut last = Ended::Exited(0);
    let mut stopped = false;
    for child in children {
        last = wait(child);
        stopped |= last == Ended::Signaled(libc::SIGINT);
    }
    // 先に終わっていた最後のコマンドが成功でも、Ctrl-C で止めたのは、この行全体。
    if stopped && signals::interrupted() {
        last = Ended::Signaled(libc::SIGINT);
    }
    // 実行中に届いた Ctrl-C は、コマンドが受け取った。次のコマンドには影響しない。
    signals::forget_interrupt();
    finish(shell, last)
}

/// パイプラインの中の1つのコマンドが使う、パイプの端。
#[derive(Default)]
struct Ends {
    input: Option<OwnedFd>,
    output: Option<OwnedFd>,
    /// `output` の反対側。次のコマンドが使う。
    next: Option<OwnedFd>,
}

/// 実行する直前の単純コマンド。語とリダイレクトは展開してある。
struct Simple<'a> {
    /// コマンド名と引数。リダイレクトだけなら空。
    words: Vec<OsString>,
    builtin: Option<Builtin>,
    redirects: Vec<redirect::Action>,
    /// 展開と代入は、リダイレクトのあとに行う(XCU 2.9.1.1)。
    assignments: &'a [Assignment],
}

impl<'a> Simple<'a> {
    fn new(command: &'a Command) -> Self {
        let CommandKind::Simple(simple) = &command.kind else {
            unreachable!("support::check() rejects other commands");
        };
        let words = expand::words(&simple.words);
        Simple {
            builtin: words.first().and_then(|name| builtins::find(name)),
            words,
            redirects: redirect::expand(&command.redirects),
            assignments: &simple.assignments,
        }
    }

    fn is_external(&self) -> bool {
        self.builtin.is_none() && !self.words.is_empty()
    }
}

/// パイプラインではない、1つのコマンド。
fn command(shell: &mut Shell, command: &Command) -> Flow {
    shell.line = command.line;
    let command = Simple::new(command);
    if command.is_external() {
        let started = launch(shell, &command, &mut Ends::default());
        let ended = wait(started);
        signals::forget_interrupt();
        return finish(shell, ended);
    }

    let mut redirected = Redirected::default();
    if let Err(err) = redirected.apply(shell, &command.redirects) {
        // コマンドは実行しない。特殊組み込みなら、シェルも終える(XCU 2.8.1)。
        let ended = redirection_failed(shell, &err);
        return match command.builtin {
            Some(builtin) if builtin.special && ended == FAILED => {
                builtins::special_failure(shell, ended.status())
            }
            _ => finish(shell, ended),
        };
    }
    run_here(shell, &command)
}

/// 組み込みコマンドか、コマンド名のないコマンドを、今のプロセスで実行する。
fn run_here(shell: &mut Shell, command: &Simple) -> Flow {
    let Some(builtin) = command.builtin else {
        assign(shell, command.assignments);
        shell.last_status = 0;
        return Flow::Continue;
    };
    let args = &command.words[1..];
    // 特殊組み込みの前の代入は、終わったあとも残る(XCU 2.9.1.2)。
    if builtin.special {
        assign(shell, command.assignments);
        return (builtin.run)(shell, args);
    }
    assign_temporarily(shell, command.assignments);
    let flow = (builtin.run)(shell, args);
    shell.variables.end_temporary();
    flow
}

/// 左から順に代入する。あとの値では、前に代入した変数を使える。
fn assign(shell: &mut Shell, assignments: &[Assignment]) {
    for Assignment { name, value, .. } in assignments {
        shell.variables.set(name, expand::value(value));
    }
}

/// 1つのコマンドの間だけ代入する。終わったら `end_temporary` を呼ぶこと。
fn assign_temporarily(shell: &mut Shell, assignments: &[Assignment]) {
    for Assignment { name, value, .. } in assignments {
        shell.variables.set_temporarily(name, expand::value(value));
    }
}

/// 起動したプロセスの番号。起動できなければ、終わったことにした結果。
type Started = Result<libc::pid_t, Ended>;

fn wait(started: Started) -> Ended {
    started.map_or_else(|ended| ended, process::wait)
}

/// 子プロセスで実行し始める。
///
/// Ctrl-C は、そのとき動いているプロセスにしか届かない。始める前か途中で押されたら、
/// まだ始めていないコマンドは始めず、見逃したかもしれないコマンドには送り直す。
fn launch(shell: &mut Shell, command: &Simple, ends: &mut Ends) -> Started {
    if signals::interrupted() {
        return Err(Ended::Signaled(libc::SIGINT));
    }
    let started = start(shell, command, ends);
    if let Ok(pid) = started
        && signals::interrupted()
    {
        process::interrupt(pid);
    }
    started
}

/// `ends` のうち、`next` だけを残して閉じる。
fn start(shell: &mut Shell, command: &Simple, ends: &mut Ends) -> Started {
    let in_pipeline = ends.input.is_some() || ends.output.is_some();
    let fork = !command.is_external()
        || signals::spawn_would_reset()
        || in_pipeline && redirect::needs_own_process(&command.redirects);
    if fork {
        return match process::fork() {
            Ok(Some(pid)) => {
                (ends.input, ends.output) = (None, None);
                Ok(pid)
            }
            Ok(None) => {
                let ended = run_in_child(shell, command, std::mem::take(ends));
                process::exit(ended.status())
            }
            Err(err) => Err(cannot_execute(shell, command, &err)),
        };
    }

    // 子プロセスが始まれば、パイプもリダイレクト先も、シェルはもう使わない。開いたまま
    // 待つと、相手が入力の終わりに気づけない。ここを出るときに閉じる。
    let mut redirected = Redirected::default();
    connect(shell, command, ends, &mut redirected)?;
    prepare(shell, command)?
        .spawn()
        .map_err(|err| cannot_execute(shell, command, &err))
}

/// `fork` した子プロセスの側。
fn run_in_child(shell: &mut Shell, command: &Simple, mut ends: Ends) -> Ended {
    // 読む側をここでも持っていると、読む相手がいなくなっても SIGPIPE が届かない。
    ends.next = None;
    let ready = connect(shell, command, &mut ends, &mut Redirected::permanent());
    if let Err(ended) = ready {
        return ended;
    }
    if command.is_external() {
        return match prepare(shell, command) {
            Ok(image) => cannot_execute(shell, command, &image.exec()),
            Err(ended) => ended,
        };
    }
    Ended::Exited(match run_here(shell, command) {
        Flow::Exit(status) => status,
        Flow::Continue | Flow::Interrupted => shell.last_status,
    })
}

/// パイプをつないでから、リダイレクトを行う(XCU 2.9.2)。
fn connect(
    shell: &Shell,
    command: &Simple,
    ends: &mut Ends,
    redirected: &mut Redirected,
) -> Result<(), Ended> {
    let pipes = [
        (ends.input.take(), libc::STDIN_FILENO),
        (ends.output.take(), libc::STDOUT_FILENO),
    ];
    let connected = pipes.into_iter().try_for_each(|(end, to)| match end {
        Some(end) => redirected.connect(end, to),
        None => Ok(()),
    });
    connected
        .and_then(|()| redirected.apply(shell, &command.redirects))
        .map_err(|err| redirection_failed(shell, &err))
}

fn redirection_failed(shell: &Shell, err: &redirect::Failure) -> Ended {
    // 名前つきパイプの相手を待つ間に、Ctrl-C が押された。
    if shell.interactive && err.error.kind() == ErrorKind::Interrupted {
        return Ended::Signaled(libc::SIGINT);
    }
    shell.error(err);
    FAILED
}

/// 外部コマンドを起動する準備をする。前に書かれた代入は、そのコマンドにだけ伝わる。
fn prepare(shell: &mut Shell, command: &Simple) -> Result<Image, Ended> {
    assign_temporarily(shell, command.assignments);
    let image = find(shell, command);
    shell.variables.end_temporary();
    image
}

/// 外部コマンドのファイルを探す。`PATH=... cmd` では、代入した PATH から探す。
fn find(shell: &Shell, command: &Simple) -> Result<Image, Ended> {
    let name = &command.words[0];
    let Some(program) = find_program(shell, name) else {
        shell.error(format_args!("{}: command not found", message::name(name)));
        return Err(NOT_FOUND);
    };
    shell
        .variables
        .environment()
        .and_then(|environment| Image::new(program, &command.words, environment))
        .map_err(|err| cannot_execute(shell, command, &err))
}

fn cannot_execute(shell: &Shell, command: &Simple, err: &io::Error) -> Ended {
    let name = command.words.first().map(OsString::as_os_str);
    let name = message::name(name.unwrap_or_default());
    shell.error(format_args!("{name}: {}", describe(err)));
    match err.kind() {
        ErrorKind::NotFound => NOT_FOUND,
        _ => NOT_EXECUTABLE,
    }
}

/// コマンドの結果を、シェルの終了ステータスにする。
fn finish(shell: &mut Shell, ended: Ended) -> Flow {
    shell.last_status = ended.status();
    if shell.interactive && ended == Ended::Signaled(libc::SIGINT) {
        // Ctrl-C で止まった。端末に出た `^C` の次の行から、プロンプトを出す。
        message::write("\n");
        return Flow::Interrupted;
    }
    Flow::Continue
}
