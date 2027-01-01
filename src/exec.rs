//! 構文木をたどって実行する(XCU 2.9)。
//!
//! `support::check` を通ったものだけを受け取る。

use std::ffi::OsString;
use std::fmt::Display;
use std::io::{self, ErrorKind};
use std::os::fd::OwnedFd;

use hermish::syntax::ast::{AndOr, Assignment, Command, CommandKind, Connector, List, Pipeline};

use crate::builtins::{self, Builtin, Flow};
use crate::message::{self, describe};
use crate::process::{self, Ended, Image};
use crate::redirect::{self, Redirected};
use crate::search::find_program;
use crate::shell::Shell;
use crate::variables::{ReadOnly, Variables};
use crate::{expand, fd, signals};

const FAILED: Ended = Ended::Exited(1);
const NOT_EXECUTABLE: Ended = Ended::Exited(126);
const NOT_FOUND: Ended = Ended::Exited(127);
/// 対話でないシェルが終わる誤り。
const FATAL: Ended = Ended::Exited(2);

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
                    children.push(Err(FAILED.into()));
                    break;
                }
            }
        }
        let started = launch(shell, |shell| start_part(shell, command, &mut ends));
        children.push(started);
        input = ends.next;
    }
    // 途中でやめたときも、前のコマンドが書き込みで止まらないように閉じておく。
    drop(input);

    // 終了ステータスは最後のコマンドのものでも、全部を待つ。
    let mut last = Ended::Exited(0);
    let mut stopped = false;
    for child in children {
        last = child.map_or_else(NotStarted::ended, process::wait);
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
    fn new(shell: &mut Shell, command: &'a Command) -> Result<Self, Fatal> {
        let CommandKind::Simple(simple) = &command.kind else {
            unreachable!("support::check() rejects other commands");
        };
        let words = expand::words(shell, &simple.words).map_err(|err| Fatal::report(shell, err))?;
        let builtin = words.first().and_then(|name| builtins::find(name));
        // `support::check` には、展開したあとの名前はわからない。
        if let Some(name) = words.first()
            && builtin.is_none()
            && builtins::is_unsupported(name)
        {
            let message = format_args!("{}: not supported yet", name.display());
            return Err(Fatal::report(shell, message));
        }
        let redirects = redirect::expand(shell, &command.redirects);
        Ok(Simple {
            builtin,
            words,
            redirects: redirects.map_err(|err| Fatal::report(shell, err))?,
            assignments: &simple.assignments,
        })
    }

    fn is_external(&self) -> bool {
        self.builtin.is_none() && !self.words.is_empty()
    }
}

/// パイプラインではない、1つのコマンド。
fn command(shell: &mut Shell, command: &Command) -> Flow {
    shell.line = command.line;
    let Ok(command) = Simple::new(shell, command) else {
        return shell.fatal(FATAL.status());
    };
    if command.is_external() {
        let ended = match launch(shell, |shell| start(shell, &command, &mut Ends::default())) {
            Ok(pid) => process::wait(pid),
            Err(NotStarted::Ended(ended)) => ended,
            Err(NotStarted::Fatal) => return shell.fatal(FATAL.status()),
        };
        signals::forget_interrupt();
        return finish(shell, ended);
    }

    let mut redirected = Redirected::default();
    if let Err(err) = redirected.apply(shell, &command.redirects) {
        // コマンドは実行しない。特殊組み込みなら、シェルも終える(XCU 2.8.1)。
        let ended = redirection_failed(shell, &err);
        return match command.builtin {
            Some(builtin) if builtin.special && ended == FAILED => shell.fatal(ended.status()),
            _ => finish(shell, ended),
        };
    }
    run_here(shell, &command)
}

/// 組み込みコマンドか、コマンド名のないコマンドを、今のプロセスで実行する。
fn run_here(shell: &mut Shell, command: &Simple) -> Flow {
    // 特殊組み込みの前の代入は、終わったあとも残る(XCU 2.9.1.2)。
    let lasting = command.builtin.is_none_or(|builtin| builtin.special);
    let set = match lasting {
        true => Variables::set,
        false => Variables::set_temporarily,
    };
    let flow = match assign(shell, command.assignments, set) {
        Err(Fatal) => shell.fatal(FATAL.status()),
        Ok(()) => match command.builtin {
            Some(builtin) => (builtin.run)(shell, &command.words[1..]),
            None => {
                shell.last_status = 0;
                Flow::Continue
            }
        },
    };
    shell.variables.end_temporary();
    flow
}

/// 代入か展開の誤り。もう知らせてある。対話でないシェルは終わる(XCU 2.8.1)。
struct Fatal;

impl Fatal {
    fn report(shell: &Shell, message: impl Display) -> Self {
        shell.error(message);
        Fatal
    }
}

/// 左から順に代入する。あとの値では、前に代入した変数を使える。
///
/// `set` が `set_temporarily` なら、終わったら `end_temporary` を呼ぶこと。
fn assign(
    shell: &mut Shell,
    assignments: &[Assignment],
    set: fn(&mut Variables, &str, Vec<u8>) -> Result<(), ReadOnly>,
) -> Result<(), Fatal> {
    for Assignment { name, value, .. } in assignments {
        let value = expand::value(shell, value).map_err(|err| Fatal::report(shell, err))?;
        set(&mut shell.variables, name, value).map_err(|err| Fatal::report(shell, err))?;
    }
    Ok(())
}

/// 起動したプロセスの番号。起動できなければ、その理由。
type Started = Result<libc::pid_t, NotStarted>;

/// コマンドを始めずに終えた。理由は、もう知らせてある。
enum NotStarted {
    /// コマンドが、こう終わったことにする。
    Ended(Ended),
    Fatal,
}

impl From<Ended> for NotStarted {
    fn from(ended: Ended) -> Self {
        NotStarted::Ended(ended)
    }
}

impl From<Fatal> for NotStarted {
    fn from(Fatal: Fatal) -> Self {
        NotStarted::Fatal
    }
}

impl NotStarted {
    /// サブシェルの中なら、どちらでも、そのサブシェルが終わるだけ。
    fn ended(self) -> Ended {
        match self {
            NotStarted::Ended(ended) => ended,
            NotStarted::Fatal => FATAL,
        }
    }
}

/// 子プロセスで実行し始める。
///
/// Ctrl-C は、そのとき動いているプロセスにしか届かない。始める前か途中で押されたら、
/// まだ始めていないコマンドは始めず、見逃したかもしれないコマンドには送り直す。
fn launch(shell: &mut Shell, start: impl FnOnce(&mut Shell) -> Started) -> Started {
    if signals::interrupted() {
        return Err(Ended::Signaled(libc::SIGINT).into());
    }
    let started = start(shell);
    if let Ok(pid) = started
        && signals::interrupted()
    {
        process::interrupt(pid);
    }
    started
}

/// パイプラインの中の1つのコマンドを始める。`ends` のうち、`next` だけを残して閉じる。
fn start_part(shell: &mut Shell, command: &Command, ends: &mut Ends) -> Started {
    if !expand::assigns(command) {
        let command = Simple::new(shell, command)?;
        return start(shell, &command, ends);
    }
    let run = |shell: &mut Shell, ends| match Simple::new(shell, command) {
        Ok(command) => run_in_child(shell, &command, ends),
        Err(Fatal) => FATAL,
    };
    fork(shell, ends, run).map_err(|err| {
        shell.error(format_args!("cannot fork: {}", describe(&err)));
        FAILED.into()
    })
}

/// 展開を終えたコマンドを始める。`ends` のうち、`next` だけを残して閉じる。
fn start(shell: &mut Shell, command: &Simple, ends: &mut Ends) -> Started {
    let in_pipeline = ends.input.is_some() || ends.output.is_some();
    let fork = !command.is_external()
        || signals::spawn_would_reset()
        // 代入の誤りは、パイプに出ることがある。シェルが書くと、読む相手を始める前に止まる。
        || in_pipeline && !command.assignments.is_empty()
        || in_pipeline && redirect::needs_own_process(&command.redirects);
    if fork {
        let run = |shell: &mut Shell, ends| run_in_child(shell, command, ends);
        let started = self::fork(shell, ends, run);
        return started.map_err(|err| cannot_execute(shell, command, &err).into());
    }

    // 子プロセスが始まれば、パイプもリダイレクト先も、シェルはもう使わない。開いたまま
    // 待つと、相手が入力の終わりに気づけない。ここを出るときに閉じる。
    let mut redirected = Redirected::default();
    connect(shell, command, ends, &mut redirected)?;
    let image = prepare(shell, command)?;
    let started = image.spawn();
    started.map_err(|err| cannot_execute(shell, command, &err).into())
}

/// 子プロセスで `run` を動かし、その結果で終わらせる。
fn fork(
    shell: &mut Shell,
    ends: &mut Ends,
    run: impl FnOnce(&mut Shell, Ends) -> Ended,
) -> io::Result<libc::pid_t> {
    match process::fork()? {
        Some(pid) => {
            (ends.input, ends.output) = (None, None);
            Ok(pid)
        }
        None => {
            let ended = run(shell, std::mem::take(ends));
            process::exit(ended.status())
        }
    }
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
            Err(err) => err.ended(),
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
fn prepare(shell: &mut Shell, command: &Simple) -> Result<Image, NotStarted> {
    let image = match assign(shell, command.assignments, Variables::set_temporarily) {
        Ok(()) => find(shell, command).map_err(NotStarted::from),
        Err(err) => Err(err.into()),
    };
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
